#!/usr/bin/env python3
"""Drive clickup-tui in a PTY from a step script on stdin; write screen evidence.

Run through `verify-clickup-tui drive RUN_ID FEATURE [-- APP_ARGS] < steps` (it supplies pyte via uv).

Step lines (blank lines and `#` comments ignored):
  wait REGEX [TIMEOUT_S]   block until the rendered screen matches (default 30s)
  expect REGEX             assert the current screen matches
  expect-not REGEX         assert the current screen does not match
  key NAME                 one key: Enter Esc Tab BackTab Backspace Up Down C-d C-u C-c, or exactly
                           one printable non-space character
  type TEXT                non-empty printable text (no control characters); only while the search
                           box or the snooze prompt is open
  snap NAME                save the screen to OUT/NAME.txt
  state NAME [FILE]        copy FILE from the run's config dir (default local_state.json) to
                           OUT/NAME.FILE; api_token lines are dropped from config.toml
  sleep SECONDS

Guards (the run reads the live workspace, so nothing may write to it or to the user's desktop).
Every step is validated before the app is forked; an invalid script exits 2 and nothing is started.
  key o / y / c / P / u    always refused: browser, clipboard, status/priority pickers (their
                           commit PUTs to ClickUp), undo of such a write
  key <other>              refused unless a KEYS name or one printable non-space character, so a
                           multi-character argument such as `cP` can never be sent verbatim
  key Enter                only in the snooze prompt or the "Map status ... to group" picker
                           (Enter opens the browser in the list and in search)
  type                     refused when empty or holding a control character (an embedded Esc or
                           CR could leave the prompt and turn later characters into list keys)
"""
import argparse, atexit, datetime, fcntl, os, pty, re, select, shutil, signal, struct, sys, termios, time

import pyte

COLS, ROWS = 160, 45
KEYS = {"Enter": b"\r", "Esc": b"\x1b", "Tab": b"\t", "BackTab": b"\x1b[Z",
        "Backspace": b"\x7f", "Up": b"\x1b[A", "Down": b"\x1b[B",
        "C-d": b"\x04", "C-u": b"\x15", "C-c": b"\x03"}
REFUSED = {"o", "y", "c", "P", "u"}
SEARCH_CUE = re.compile(r"\[↑/↓\] select \[Enter\] open \[Esc\] cancel")
SNOOZE_CUE = re.compile(r"Days:.*\[Esc\] cancel  \[Enter\] confirm")
GROUP_PICKER_CUE = re.compile(r'Map status ".*" to group')

ap = argparse.ArgumentParser()
for a in ("--bin", "--home", "--pidfile", "--out", "--rev"):
    ap.add_argument(a, required=True)
ap.add_argument("app_args", nargs="*", help="arguments for clickup-tui itself, after --")
args = ap.parse_args()
if args.app_args[:1] == ["--"]:  # some argparse versions keep the separator
    args.app_args = args.app_args[1:]
os.makedirs(args.out, exist_ok=True)
log = open(os.path.join(args.out, "transcript.log"), "a")
raw = open(os.path.join(args.out, "pty-raw.bin"), "ab")


def note(msg):
    line = f"{datetime.datetime.now().isoformat(timespec='milliseconds')} {msg}"
    print(line)
    log.write(line + "\n")
    log.flush()

def step_error(op, arg):
    """Static refusal of a step that could send anything but one known, allowed key."""
    if op == "key":
        if arg in REFUSED:
            return f"key {arg!r} refused (browser, clipboard or a ClickUp write)"
        if arg not in KEYS and not (len(arg) == 1 and arg.isprintable() and arg != " "):
            return f"key {arg!r} refused: not a known key name or a single printable character"
    elif op == "type":
        if not arg or any(not ch.isprintable() for ch in arg):
            return "type refused: empty text or a control character (it could leave the prompt)"
    return None


# Validate every step before the app starts, so a bad script never reaches the live workspace.
STEPS = [l.rstrip("\n") for l in sys.stdin]
for n, line in enumerate(STEPS, 1):
    if not line.strip() or line.lstrip().startswith("#"):
        continue
    op, _, arg = line.strip().partition(" ")
    err = step_error(op, arg)
    if err:
        note(f"RESULT FAIL step {n}: {err} (nothing was started)")
        sys.exit(2)



screen = pyte.Screen(COLS, ROWS)
stream = pyte.ByteStream(screen)
env = dict(os.environ, HOME=args.home, TERM="xterm-256color", COLUMNS=str(COLS), LINES=str(ROWS))
# CLICKUP_API_TOKEN comes from `verify-clickup-tui drive`, resolved from this run's config; the
# app cannot run `op` itself here because op needs the real HOME and the app needs the isolated one.
pid, fd = pty.fork()
if pid == 0:
    os.execve(args.bin, [args.bin, *args.app_args], env)
fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", ROWS, COLS, 0, 0))
os.kill(pid, signal.SIGWINCH)
with open(args.pidfile, "w") as f:
    f.write(str(pid))
note(f"started {args.bin} {' '.join(args.app_args)} pid={pid} HOME={args.home} rev={args.rev} size={COLS}x{ROWS}")


def pump(timeout):
    r, _, _ = select.select([fd], [], [], timeout)
    if r:
        try:
            data = os.read(fd, 65536)
        except OSError:
            return False
        if not data:
            return False
        raw.write(data)
        stream.feed(data)
    return True


def text():
    # Not screen.display: pyte 0.8.2 raises IndexError on the empty right half of some wide chars (emoji in task names).
    return "\n".join("".join(screen.buffer[y][x].data for x in range(COLS)).rstrip() for y in range(ROWS))


def reap_on_crash():
    if os.path.exists(args.pidfile):
        os.kill(pid, signal.SIGTERM)
        os.waitpid(pid, 0)
        os.remove(args.pidfile)
        note(f"harness crashed; sent SIGTERM to pid {pid}")


def on_crash(kind, exc, tb):
    note(f"RESULT FAIL {type(exc).__name__}: {exc}")
    sys.__excepthook__(kind, exc, tb)


atexit.register(reap_on_crash)
sys.excepthook = on_crash


def settle(quiet=0.3, cap=3.0):
    end = time.time() + cap
    last = text()
    calm = time.time()
    while time.time() < end:
        pump(0.05)
        now = text()
        if now != last:
            last, calm = now, time.time()
        elif time.time() - calm >= quiet:
            return


class AppGone(Exception):
    pass


def send(b):
    try:
        os.write(fd, b)
    except OSError:
        raise AppGone("clickup-tui exited before this step; see pty-raw.bin for its last output")
    settle()


failed = None
for n, line in enumerate(STEPS, 1):
    line = line.rstrip("\n")
    if not line.strip() or line.lstrip().startswith("#"):
        continue
    op, _, arg = line.strip().partition(" ")
    note(f"step {n}: {line.strip()}")
    if op == "wait":
        parts = arg.rsplit(" ", 1)
        pat, limit = (parts[0], float(parts[1])) if len(parts) == 2 and re.fullmatch(r"\d+(\.\d+)?", parts[1]) else (arg, 30.0)
        end = time.time() + limit
        while not re.search(pat, text()) and time.time() < end:
            pump(0.1)
        if not re.search(pat, text()):
            failed = f"step {n}: timed out after {limit}s waiting for /{pat}/"
        else:
            settle()
    elif op == "expect":
        if not re.search(arg, text()):
            failed = f"step {n}: screen does not match /{arg}/"
    elif op == "expect-not":
        if re.search(arg, text()):
            failed = f"step {n}: screen unexpectedly matches /{arg}/"
    elif op == "key":
        screen_now = text()
        if step_error(op, arg):
            failed = f"step {n}: {step_error(op, arg)}"
        elif arg == "Enter" and not (SNOOZE_CUE.search(screen_now) or GROUP_PICKER_CUE.search(screen_now)):
            failed = f"step {n}: Enter refused outside the snooze prompt and group picker (it opens the browser)"
        else:
            send(KEYS.get(arg, arg.encode()))
    elif op == "type":
        screen_now = text()
        if step_error(op, arg):
            failed = f"step {n}: {step_error(op, arg)}"
        elif not (SEARCH_CUE.search(screen_now) or SNOOZE_CUE.search(screen_now)):
            failed = f"step {n}: type refused: neither the search box nor the snooze prompt is open"
        else:
            for ch in arg:
                send(ch.encode())
    elif op == "snap":
        path = os.path.join(args.out, f"{arg}.txt")
        with open(path, "w") as f:
            f.write(f"# clickup-tui rev={args.rev} snap={arg} at={datetime.datetime.now().isoformat()}\n{text()}\n")
        note(f"saved {path}")
    elif op == "state":
        name, _, fname = arg.partition(" ")
        fname = fname or "local_state.json"
        src = os.path.join(args.home, ".config/clickup-tui", fname)
        dst = os.path.join(args.out, f"{name}.{fname}")
        if os.path.exists(src):
            with open(src) as s, open(dst, "w") as d:
                d.writelines(l for l in s if not l.startswith("api_token"))
            note(f"saved {dst}")
        else:
            failed = f"step {n}: {src} does not exist"
    elif op == "sleep":
        end = time.time() + float(arg)
        while time.time() < end:
            pump(0.1)
    else:
        failed = f"step {n}: unknown op {op!r}"
    if failed:
        with open(os.path.join(args.out, "FAILED.txt"), "w") as f:
            f.write(f"{failed}\n\n{text()}\n")
        break

# Ctrl+C is the app's quit from every mode (README "Keybindings"), so no mode-specific exit dance.
try:
    os.write(fd, b"\x03")
except OSError:
    pass
deadline = time.time() + 5
status = None
while time.time() < deadline:
    pump(0.1)
    done, st = os.waitpid(pid, os.WNOHANG)
    if done:
        status = os.waitstatus_to_exitcode(st)
        break
if status is None:
    os.kill(pid, signal.SIGTERM)
    status = os.waitstatus_to_exitcode(os.waitpid(pid, 0)[1])
    note(f"TUI did not exit on q; sent SIGTERM to pid {pid}")
os.remove(args.pidfile)
note(f"TUI exited with {status}")
if failed:
    note(f"RESULT FAIL {failed}")
    sys.exit(1)
note("RESULT PASS")
