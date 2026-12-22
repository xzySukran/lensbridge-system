#!/usr/bin/env bash
# Full local end-to-end test (Linux/macOS): server + headless PC app + Rust fake phone
# + the browser JavaScript (via Node.js). Requires cargo and node >= 20.
set -euo pipefail
cd "$(dirname "$0")/.."   # = system/
PHONE=../iphone-web
cargo build --release -q -p lensbridge-server -p lensbridge
cargo build --release -q -p lensbridge --example fake_phone
cargo run -q -p lb-protocol --example vectors > /tmp/lb-vectors.json
node $PHONE/tests/vectors.test.mjs /tmp/lb-vectors.json
# the committed fixture in iphone-web must match what the Rust code produces
cmp -s /tmp/lb-vectors.json $PHONE/tests/vectors.json || { echo 'iphone-web/tests/vectors.json is outdated'; exit 1; }

rm -f /tmp/lb-host.out /tmp/lb-host.log
LB_LISTEN=127.0.0.1:18080 LB_WEB_DIR=$PHONE/public LB_STUN="" target/release/lensbridge-server >/tmp/lb-server.log 2>&1 &
SERVER=$!
HOME=$(mktemp -d) target/release/lensbridge --headless --server ws://127.0.0.1:18080/ws >/tmp/lb-host.out 2>/tmp/lb-host.log &
HOST=$!
trap 'kill $HOST $SERVER 2>/dev/null || true' EXIT
for _ in $(seq 50); do grep -q pairing /tmp/lb-host.out 2>/dev/null && break; sleep 0.1; done
CODE=$(head -1 /tmp/lb-host.out | node -e 'let s="";process.stdin.on("data",d=>s+=d).on("end",()=>console.log(JSON.parse(s).code))')
PIN=$(head -1 /tmp/lb-host.out | node -e 'let s="";process.stdin.on("data",d=>s+=d).on("end",()=>console.log(JSON.parse(s).pin))')

echo "== Rust fake phone, wrong PIN (expect rejection)"
set +e; target/release/examples/fake_phone ws://127.0.0.1:18080/ws "$CODE" 000000 1; rc=$?; set -e
[ "$PIN" = "000000" ] || [ $rc -eq 2 ]
echo "== Rust fake phone, correct PIN, 5 s of H.264 video"
LB_SAVE_OFFER=/tmp/lb-offer.sdp target/release/examples/fake_phone ws://127.0.0.1:18080/ws "$CODE" "$PIN" 5
sleep 1
grep '"event":"video"' /tmp/lb-host.out | tail -2
echo "== Browser JavaScript (session.js) against the Rust host"
node $PHONE/tests/e2e.test.mjs ws://127.0.0.1:18080/ws "$CODE" "$PIN" /tmp/lb-offer.sdp
echo "== 3 wrong PINs: code must be replaced"
for p in 111111 222222 333333; do [ "$p" = "$PIN" ] || target/release/examples/fake_phone ws://127.0.0.1:18080/ws "$CODE" $p 1 >/dev/null || true; done
sleep 1
NEWCODE=$(grep '"pairing"' /tmp/lb-host.out | tail -1 | node -e 'let s="";process.stdin.on("data",d=>s+=d).on("end",()=>console.log(JSON.parse(s).code))')
[ "$NEWCODE" != "$CODE" ] || { echo "code was not rotated"; exit 1; }
echo "rotated: $CODE -> $NEWCODE"
echo "ALL E2E TESTS PASSED"
