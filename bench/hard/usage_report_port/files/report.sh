#!/usr/bin/env bash
# nightly usage report
set -eu
export LC_ALL=C

if [ $# -lt 2 ]; then
    echo "usage: report.sh ACCOUNTS LOG..." >&2
    exit 2
fi
accounts=$1
shift
for f in "$accounts" "$@"; do
    [ -r "$f" ] || { echo "report.sh: cannot read $f" >&2; exit 1; }
done

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

# one clean stream: retries removed, paths normalised
for f in "$@"; do
    tr -d '\r' < "$f"
    echo
done |
awk '
    NF < 7 || $1 ~ /^#/ { next }
    {
        $4 = toupper($4)
        sub(/\?.*/, "", $5)
        gsub(/\/[0-9]+/, "/:id", $5)
        sub(/\/$/, "", $5)
        if ($5 == "") $5 = "/"
        print
    }
' |
sort -s -u -k1,1 > "$tmp/requests"

awk '!/^#/ && NF >= 3 { print $1, $2, tolower($3), $4 + 0 }' "$accounts" | sort -k1,1 > "$tmp/accounts"

# per key totals
awk '
    {
        key = $3
        n[key]++
        kib[key] += int(($7 + 1023) / 1024)
        if ($6 >= 500) err[key]++
        else if ($6 == 429) limited[key]++
        if ($8 > 1000) slow[key]++
        if ($8 > worst[key]) worst[key] = $8
        ms[key] += $8
    }
    END {
        for (k in n)
            print k, n[k], kib[k], err[k] + 0, limited[k] + 0, slow[k] + 0, worst[k], ms[k] / n[k]
    }
' "$tmp/requests" | sort -k1,1 > "$tmp/totals"

echo "== accounts =="
join -a 1 -e - -o 1.1,1.2,1.3,1.4,2.2,2.3,2.4,2.5,2.6,2.7,2.8 "$tmp/accounts" "$tmp/totals" |
awk '
    BEGIN {
        base["pro"] = 49; base["ent"] = 499
        quota["free"] = 1000; quota["pro"] = 5000; quota["ent"] = 100000
        price["free"] = 0; price["pro"] = 0.00125; price["ent"] = 0.000625
    }
    {
        plan = $3
        if (!(plan in quota)) plan = "free"
        used = $6 == "-" ? 0 : $6
        over = used - quota[plan]
        if (over < 0) over = 0
        due = (base[plan] + over * price[plan]) * (1 - $4 / 100)
        if (due < 0) due = 0
        worst = $10 == "-" ? "none" : $10
        printf "%-12.12s %-5s req=%d kib=%d err=%d limited=%d slow=%d worst=%s avg=%d due=%.2f\n", \
            $2, plan, $5, used, $7, $8, $9, worst, $11 + 0.5, due
        revenue += due
        volume += used
    }
    END {
        print "accounts: " NR
        print "kib: " volume
        print "revenue: " revenue
    }
'

echo
echo "== top paths =="
awk '{ print $4 " " $5 }' "$tmp/requests" | sort | uniq -c | sort -rn | head -n 8 |
    awk '{ printf "%5d %s %s\n", $1, $2, $3 }'

echo
echo "== slowest =="
sort -k8,8gr -k2,2 "$tmp/requests" | head -n 5 | awk '{ print $2, $3, $5, $8 }'

echo
echo "== unknown keys =="
awk '{ print $3 }' "$tmp/requests" | sort | uniq -c |
awk -v known="$tmp/accounts" '
    BEGIN { while ((getline line < known) > 0) { split(line, a, " "); seen[a[1]] = 1 } }
    !($2 in seen) { print $2 ":" $1 }
' | sort -t: -k2,2n -k1,1r | paste -s -d, -

echo
echo "== days =="
awk '
    {
        d = substr($2, 1, 10)
        total[d] += $7
        count[d]++
        if ($6 !~ /^2/) bad[d] = bad[d] " " $6
    }
    END {
        for (d in total) {
            share = bad[d] == "" ? 0 : split(bad[d], x, " ") / count[d]
            print d, count[d], total[d], share
        }
    }
' "$tmp/requests" | sort
