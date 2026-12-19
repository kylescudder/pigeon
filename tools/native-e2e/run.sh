#!/usr/bin/env bash
# Drives the real desktop app through WebDriver against the disposable IMAP and
# SMTP server from tools/mail-test, on an isolated Docker network. Synthetic
# mail and throwaway keyrings only; no host ports or real accounts are used.
# Evidence (logs, screenshots) goes to evidence/native-e2e/.
set -euo pipefail
repo="$(cd "$(dirname "$0")/../.." && pwd)"
server="pigeon-native-e2e-$$"
pki="$server-pki"
cleanup() {
  docker rm -f "$server" >/dev/null 2>&1 || true
  docker volume rm "$pki" >/dev/null 2>&1 || true
}
trap cleanup EXIT INT TERM

docker build -q -t pigeon-linux-dev "$repo/tools/linux-dev" >/dev/null
docker build -q -t pigeon-native-e2e "$repo/tools/native-e2e" >/dev/null
docker build -q -t pigeon-mail-test "$repo/tools/mail-test" >/dev/null
docker volume create "$pki" >/dev/null
docker run -d --name "$server" -v "$pki":/pki pigeon-mail-test >/dev/null
ready=false
for _ in {1..30}; do
  if docker exec "$server" python3 -c 'import socket; [socket.create_connection(("127.0.0.1",p),2).close() for p in (993,465,587)]' >/dev/null 2>&1; then
    ready=true
    break
  fi
  sleep 1
done
if [ "$ready" != true ]; then
  docker logs "$server"
  exit 1
fi

rm -rf "$repo/evidence/native-e2e"
mkdir -p "$repo/evidence/native-e2e"
# node_modules lives in a volume so a macOS checkout keeps its own.
docker run --rm --network "container:$server" \
  -v "$repo":/src -v "$pki":/pki:ro \
  -v pigeon-native-node-modules:/src/node_modules \
  -v pigeon-cargo:/usr/local/cargo/registry -v pigeon-target:/src/target \
  ${CI:+-e CI=true} \
  pigeon-native-e2e tools/native-e2e/in-container.sh
