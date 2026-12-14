#!/bin/sh
# Build the C library of the port (crates/capi) and put the static library
# where the Swift package links it from: swift/lib/libsqlite3_capi.a.
set -e
here=$(cd "$(dirname "$0")" && pwd)
cd "$here/.."
cargo build --release -p sqlite3-capi
mkdir -p "$here/lib"
cp target/release/libsqlite3_capi.a "$here/lib/"
echo "built $here/lib/libsqlite3_capi.a"
