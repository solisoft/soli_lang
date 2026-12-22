#!/bin/bash
# Each expression of the corpus (stdin) printed on the VM, against what the
# tree-walker printed for it (expressions.expected, line for line). The
# tree-walker is gone: its answers were recorded with the last binary that
# had it (`soli --tree -e "print(expr)"`, normalised as below).
S="${SOLI:-./target/release/soli}"
EXPECTED="${EXPECTED:-$(dirname "$0")/expressions.expected}"
norm() { sed -E 's/ at [0-9]+:[0-9]+//g' | tr '\n' ' '; }
diffs=0; total=0
exec 3< "$EXPECTED"
while IFS= read -r expr || [[ -n "$expr" ]]; do
  IFS= read -r w <&3
  [ -z "$expr" ] && continue
  total=$((total+1))
  v=$("$S" --vm -e "print($expr)" 2>&1 | head -2 | norm)
  # `read` drops the trailing space `norm` leaves; compare without it.
  if [ "$w" != "${v% }" ] && [ "$w" != "$v" ]; then
    diffs=$((diffs+1))
    printf "DIFF  %s\n        walker: %s\n        vm    : %s\n" "$expr" "${w:0:72}" "${v:0:72}"
  fi
done
echo "--- $diffs divergences out of $total ---"
# Exit non-zero so this is usable as a CI gate. Without it the job could only
# ever be green, which is worse than not having the job.
# Run without its corpus on stdin, it checked nothing: that is not a pass.
if [ "$total" -eq 0 ]; then
  echo "nothing was read from stdin" >&2
  exit 2
fi
[ "$diffs" -eq 0 ]
