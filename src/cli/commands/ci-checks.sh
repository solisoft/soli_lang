set -euo pipefail
report="$RUNNER_TEMP/soli.sarif"
help=$(soli --help 2>&1)
if grep -q -- '--format sarif' <<< "$help"; then
  args=()
  if [[ -n "$BASE_SHA" ]]; then args+=(--base "$BASE_SHA"); fi
  soli ci "${args[@]}" --format sarif > "$report"
else
  # Soli 3.7.5 provides full verification with JSON diagnostics.
  result=0
  soli verify --json > "$RUNNER_TEMP/verify.json" || result=$?
  jq -e '{
    version: "2.1.0",
    runs: [{
      tool: {driver: {name: "Soli"}},
      invocations: [{executionSuccessful: (.exit != 2), exitCode: .exit}],
      properties: {steps: .steps},
      results: [.diagnostics[] | {
        ruleId: (.code // "soli"),
        level: (if .severity == "warning" then "warning" else "error" end),
        message: {text: (.code // "Soli diagnostic")},
        locations: [{physicalLocation: {
          artifactLocation: {uri: (.file | split("/") | map(@uri) | join("/"))},
          region: {startLine: (.line // 1)}
        }}]
      }]
    }]
  }' "$RUNNER_TEMP/verify.json" > "$report"
  exit "$result"
fi
