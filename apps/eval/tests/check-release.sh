#!/usr/bin/env bash
set -euo pipefail
export LC_ALL=C
binary=${1:?release binary required}
# Both markers must already exist in source fixtures, outside the runtime allowlist.
grep -Fq 'pricing-comparison-card' apps/eval/tests/zbench.test.ts
grep -Fq 'SYNTH-PROMPT' apps/eval/tests/trace.test.ts
grep -aFq 'Compare one task across setups.' "$binary"
for private in "$HOME/" "$PWD/" 'pricing-comparison-card' 'SYNTH-PROMPT'; do
    if grep -aFq -- "$private" "$binary"; then
        echo 'Build path or test fixture present in release binary' >&2
        exit 1
    else
        test "$?" = 1
    fi
done