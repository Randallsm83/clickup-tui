#!/usr/bin/env bash
# Check the write-back rules of clickup-tui. SKILL.md explains every line this prints.
#
#   run.sh              check each rule in model/ with TLC, then replay the model's steps
#                       on the real App (conformance/)
#   run.sh --self-test  show that each rule can fail, on deliberately broken models
#
# Exit status: 0  every rule holds
#              3  only the findings recorded in findings.tsv fail
#              1  something differs from the record: a new failure, a changed trace,
#                 a model step the code no longer takes, or a stale findings.tsv line
#              2  a tool is missing or could not run
set -euo pipefail

skill_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
repo=$(cd "$skill_dir/../../.." && pwd)
state_home=${XDG_STATE_HOME:-$HOME/.local/state}
evidence=$state_home/verify-clickup-tui/formal-write-back/$(date -u +%Y%m%dT%H%M%SZ)-$$
target=${CARGO_TARGET_DIR:-$state_home/formal-clickup-tui/target}
jar=${TLA2TOOLS_JAR:-$HOME/.cache/tlaplus/tla2tools-1.7.4.jar}
jar_sha256=936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88
jar_url=https://github.com/tlaplus/tlaplus/releases/download/v1.7.4/tla2tools.jar
java_pin=java@temurin-21.0.13+9.0.LTS
# The files the model and the replay describe. Keep in step with the coverage record.
covered="src/app.rs src/main.rs src/events.rs src/api.rs src/models.rs"

die() {
    echo "ERROR: $*" >&2
    exit 2
}

sha256() {
    if command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "$1" | cut -d' ' -f1
    else
        sha256sum "$1" | cut -d' ' -f1
    fi
}

[ -f "$jar" ] || die "TLC is not at $jar. Fetch it and run again:
  mkdir -p \"$(dirname "$jar")\" && curl -fL -o \"$jar\" $jar_url"
[ "$(sha256 "$jar")" = "$jar_sha256" ] || die "$jar is not tla2tools 1.7.4 (sha256 must be $jar_sha256).
  Replace it from $jar_url"

if command -v mise >/dev/null 2>&1; then
    java=(mise exec "$java_pin" -- java)
elif command -v java >/dev/null 2>&1; then
    java=(java)
    echo "NOTICE mise is not on PATH: using $(command -v java) in place of $java_pin"
else
    die "no Java. Put mise on PATH (it provides $java_pin) or install a JDK 11 or newer"
fi

# tlc <dir> <config>: check <dir>/<config>.cfg, output in <dir>/<config>.out, TLC's exit status.
# One worker, so a failing rule always reports its shortest trace.
tlc() {
    (cd "$1" && "${java[@]}" -XX:+UseParallelGC -cp "$jar" tlc2.TLC -workers 1 \
        -metadir "$1/tlc-states/$2" -config "$2.cfg" WriteBack.tla) >"$1/$2.out" 2>&1
}

# The steps of a failing trace, one name per line.
trace_steps() {
    sed -n -e 's/^State \([0-9]*\): <Initial predicate>.*/      \1. start/p' \
        -e 's/^State \([0-9]*\): <\([A-Za-z]*\) line .*/      \1. \2/p' "$1"
}

self_test_failed=0

# mutant <name> <config> <expected TLC status> <sed program> <the code change it stands for>
mutant() {
    local dir=$evidence/self-test/$1 status=0
    mkdir -p "$dir"
    cp "$skill_dir"/model/*.cfg "$dir/"
    sed -e "$4" "$skill_dir/model/WriteBack.tla" >"$dir/WriteBack.tla"
    if cmp -s "$dir/WriteBack.tla" "$skill_dir/model/WriteBack.tla"; then
        echo "STALE   $1: its edit no longer matches model/WriteBack.tla; update it in run.sh"
        self_test_failed=1
        return
    fi
    tlc "$dir" "$2" || status=$?
    if [ "$status" = 12 ] && [ "$3" = 12 ] && grep -q "Invariant $2 is violated" "$dir/$2.out"; then
        echo "CAUGHT  $2 fails when $5"
    elif [ "$status" = 0 ] && [ "$3" = 0 ]; then
        echo "HOLDS   $2 holds when $5"
    else
        echo "MISSED  $2 gave TLC status $status, expected $3, when $5 (see $dir/$2.out)"
        self_test_failed=1
    fi
}

if [ "${1:-}" = "--self-test" ]; then
    mutant no-busy-check OneWriteInFlight 12 \
        '/App::can_write refuses otherwise/d' \
        "App::can_write stops refusing while a write is pending"
    mutant undo-arms-redo UndoRestoresLastChange 12 \
        's|IF pending # None /\\ pending.kind = "User"|IF pending # None|' \
        "App::write_succeeded arms undo after an Undo write too"
    mutant no-generation-guard ViewMatchesAfterCleanRefresh 12 \
        's|IF f\.gen = gen |IF TRUE |' \
        "handle_fetch applies a refresh of an older generation"
    mutant no-rollback ViewMatchesAfterUndisturbedWrite 12 \
        's|THEN \[local EXCEPT !\[u\.task\] = pending\.previous\]|THEN local|' \
        "App::write_failed leaves the changed value on screen"
    mutant drop-disturbed-refresh ViewMatchesClickUp 0 \
        's|IF f\.gen = gen |IF f.gen = gen /\\ f.clean |' \
        "a refresh that overlapped a write is dropped (one shape of a fix for F1, not in the code)"
    echo "evidence: $evidence/self-test"
    exit "$self_test_failed"
elif [ $# -gt 0 ]; then
    die "unknown argument $1 (the only option is --self-test)"
fi

# Has the covered code moved since the model was last confirmed against it?
# shellcheck disable=SC2016  # the backticks are literal Markdown
sync=$(sed -n 's/^Sync commit: `\([0-9a-f]\{40\}\)`.*/\1/p' "$skill_dir/SKILL.md")
[ -n "$sync" ] || die "SKILL.md has no 'Sync commit:' line"
unchecked=""
if git -C "$repo" cat-file -e "$sync^{commit}" 2>/dev/null; then
    # shellcheck disable=SC2086  # $covered is a list of paths
    changed=$(git -C "$repo" diff --name-only "$sync" -- $covered | tr '\n' ' ')
    if [ -n "$changed" ]; then
        unchecked="covered code changed since sync commit ${sync:0:7}: $changed"
    else
        echo "covered code is unchanged since sync commit ${sync:0:7}"
    fi
else
    unchecked="cannot compare with sync commit ${sync:0:7}: $repo has no such commit"
fi
# Printed first and again with the result: a PASS says nothing about code the model was
# never compared with.
drift_notice() {
    [ -z "$unchecked" ] || echo "NOTICE $unchecked
       Do 'When the covered code changed' in SKILL.md: the rows marked \"reading\" are unverified until then."
}
drift_notice

mkdir -p "$evidence/model"
cp "$skill_dir"/model/* "$evidence/model/"
differs=0
known=0

for config_file in "$skill_dir"/model/*.cfg; do
    config=$(basename "$config_file" .cfg)
    recorded=$(awk -F'\t' -v c="$config" '$2 == c { print $1 " " $3 }' "$skill_dir/findings.tsv")
    status=0
    tlc "$evidence/model" "$config" || status=$?
    case $status in
    0)
        if [ -n "$recorded" ]; then
            echo "PASS  $config  [STALE RECORD: findings.tsv says ${recorded%% *} fails here]"
            differs=1
        else
            echo "PASS  $config"
        fi
        ;;
    12)
        states=$(grep -c '^State [0-9]*:' "$evidence/model/$config.out" || true)
        if [ -z "$recorded" ]; then
            echo "FAIL  $config  [NEW]"
            differs=1
        elif [ "${recorded##* }" = "$states" ]; then
            echo "FAIL  $config  [KNOWN ${recorded%% *}]"
            known=1
        else
            echo "FAIL  $config  [CHANGED ${recorded%% *}: trace has $states states, recorded ${recorded##* }]"
            differs=1
        fi
        trace_steps "$evidence/model/$config.out"
        ;;
    *)
        tail -n 20 "$evidence/model/$config.out" >&2
        die "TLC could not check $config (status $status, output in $evidence/model/$config.out)"
        ;;
    esac
done

if [ "${FV_SKIP_CONFORMANCE:-0}" = 1 ]; then
    echo "NOTICE conformance replay skipped: the model was checked, but not compared with the code"
else
    command -v cargo >/dev/null 2>&1 || die "cargo is not on PATH; the replay on the real App needs it"
    status=0
    CARGO_TARGET_DIR=$target cargo run --locked --quiet \
        --manifest-path "$skill_dir/conformance/Cargo.toml" \
        >"$evidence/conformance.out" 2>"$evidence/conformance.err" || status=$?
    if [ "$status" -gt 1 ]; then
        tail -n 30 "$evidence/conformance.err" >&2
        die "the conformance replay did not build or run (status $status); the covered code may have changed shape"
    fi
    if grep '^DIVERGES ' "$evidence/conformance.out"; then
        differs=1
    fi
    echo "CONFORMS  $(grep -c '^CONFORMS ' "$evidence/conformance.out" || true) statements of the model hold on the real App"
    while IFS= read -r line; do
        config=${line#* }
        config=${config%%:*}
        id=$(awk -F'\t' -v c="$config" '$2 == c { print $1 }' "$skill_dir/findings.tsv")
        case $line in
        "REPRODUCED "*)
            if [ -n "$id" ]; then
                echo "REPRODUCED  [KNOWN $id] ${line#* }"
            else
                echo "REPRODUCED  [NOT RECORDED] ${line#* }"
                differs=1
            fi
            ;;
        *)
            echo "NOT REPRODUCED  ${id:+[STALE RECORD: $id] }${line#* }"
            differs=1
            ;;
        esac
    done < <(grep -E '^(NOT-)?REPRODUCED ' "$evidence/conformance.out" || true)
fi

echo "evidence: $evidence"
if [ "$differs" = 1 ]; then
    echo "RESULT: differs from the record. SKILL.md, 'Read the result', says what each marked line means."
    drift_notice
    exit 1
elif [ "$known" = 1 ]; then
    echo "RESULT: no new failure. Only the findings recorded in findings.tsv fail."
    drift_notice
    exit 3
fi
echo "RESULT: every rule holds."
drift_notice
