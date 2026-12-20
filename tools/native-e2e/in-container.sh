#!/usr/bin/env bash
# Runs inside the pigeon-native-e2e image on the mail server's network; see run.sh.
set -euo pipefail
cd /src
evidence=/src/evidence/native-e2e
# Update this when adding or removing a native journey, so a test that stops
# being found or run fails the job instead of vanishing.
expected="${NATIVE_E2E_EXPECTED:-4}"

HUSKY=0 bun install --frozen-lockfile
# A debug build of the shipped binary, with the production frontend embedded.
bun run tauri build --debug --no-bundle
# Copy it out: building the test target rebuilds target/debug/pigeon without
# the embedded frontend.
app=/tmp/pigeon-app/pigeon
mkdir -p "$(dirname "$app")"
cp target/debug/pigeon "$app"

cargo test --locked -p pigeon --lib
set -o pipefail
PIGEON_E2E_APP="$app" PIGEON_E2E_EVIDENCE="$evidence" xvfb-run -a \
  cargo test --locked -p pigeon --test native_e2e -- --ignored --test-threads=1 \
  2>&1 | tee "$evidence/run.log"
passed="$(sed -n 's/^test result: ok\. \([0-9]*\) passed.*/\1/p' "$evidence/run.log" | tail -1)"
if [ "${passed:-0}" != "$expected" ]; then
  echo "expected $expected native journeys to pass, but ${passed:-0} did" >&2
  exit 1
fi
