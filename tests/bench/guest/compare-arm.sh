#!/bin/sh
# compare-arm.sh <qemu-system-aarch64> [runs]: work.rs on this PC, in QEMU's emulator and in the prototype.
# Median time in ms of all runs; stops when any result differs from the real processor's.
set -e
cd "$(dirname "$0")/../target"
qemu=$1 runs=${2:-5} all=arm-runs.tsv
: > $all
note() { tr -d '\r' | awk -F'\t' -v OFS='\t' -v how="$1" 'NF == 3 { print how, $1, $2, $3 }' >> $all; }
q() { timeout 300 "$qemu" -M virt -cpu $1 -m 1024 -nic none -display none -monitor none -serial stdio -kernel guest/$2 2>/dev/null; }
i=0
while [ $i -lt $runs ]; do
    guest/work-native.exe | note native
    q max work-arm | note qemu
    q max,pauth-impdef=on work-arm-signed | note qemu-signed
    release/arm.exe guest/work-arm 2>/dev/null | note new
    release/arm.exe guest/work-arm-signed 2>/dev/null | note new-signed
    release/arm.exe guest/work-arm-signed direct 2>/dev/null | note new-signed-direct
    i=$((i + 1))
done
release/arm.exe guest/work-arm interpret 2>/dev/null | note interpreter
sort -t"$(printf '\t')" -k1,1 -k2,2 -k3,3n $all | awk -F'\t' -v runs=$runs '
    { key = $1 FS $2; n[key]++; t[key, n[key]] = $3 / 1e6; if (!($2 in r)) r[$2] = $4; if (r[$2] != $4) { print "DIFFERENT RESULT: " $0; bad = 1; exit 1 } }
    END { if (bad) exit 1
        split("native qemu new qemu-signed new-signed new-signed-direct interpreter", how, " ")
        printf "program"; for (i = 1; i <= 7; i++) printf "\t%s", how[i]; print ""
        for (p in r) { printf "%s", p; for (i = 1; i <= 7; i++) { key = how[i] FS p; m = t[key, int((n[key] + 1) / 2)]; if (!n[key]) { print "missing " key; exit 1 }; printf "\t%.1f", m; s[i] += log(m); if (p !~ /run/) h[i] += log(m) } print ""; c++; if (p !~ /run/) hc++ }
        printf "times native, hot"; for (i = 1; i <= 7; i++) printf "\t%.2f", exp((h[i] - h[1]) / hc); print ""
        printf "times native, all"; for (i = 1; i <= 7; i++) printf "\t%.2f", exp((s[i] - s[1]) / c); print "" }'
