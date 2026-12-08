#!/bin/sh
# Regenerate crates/sqlite3/src/parse/token.rs, keywords.rs, tables.rs,
# error.rs and vdbe/opcodes.rs from the C sources of SQLite.
#
# usage: tools/codegen/run.sh PATH/TO/sqlite-src-3540100
#
# Builds lemon and mkkeywordhash from the SQLite tree, runs lemon on
# parse.y to get the token codes and fallback table, lists the keywords
# with list_keywords.c, then writes the Rust files with gen.py and formats
# them with rustfmt.  The opcode table comes from opcodes.h and opcodes.c,
# made as C's makefile makes them (mkopcodeh.tcl and mkopcodec.tcl run by
# the jimsh bundled with autosetup).
set -eu
SRC=$(cd "$1" && pwd)
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT

cc -O1 -o "$WORK/lemon" "$SRC/tool/lemon.c"
cc -O1 -o "$WORK/mkkeywordhash" "$SRC/tool/mkkeywordhash.c"
cp "$SRC/src/parse.y" "$SRC/tool/lempar.c" "$WORK/"
(cd "$WORK" && ./lemon -S parse.y >/dev/null)
"$WORK/mkkeywordhash" > "$WORK/keywordhash.h"
python3 -c "print(','.join('X(%d)'%i for i in range(256)))" > "$WORK/u2l.inc"
grep '#define TK_' "$WORK/parse.h" \
  | awk '{printf "if(t==%s) return \"%s\";\n",$3,$2}' > "$WORK/tknames.inc"
cc -w -I"$WORK" -o "$WORK/list_keywords" "$HERE/list_keywords.c"
"$WORK/list_keywords" > "$WORK/kwlist.txt"
OUT="$ROOT/crates/sqlite3/src/parse"
python3 "$HERE/gen.py" "$WORK" "$OUT"
python3 "$HERE/mkparser.py" "$WORK/parse.c" > "$OUT/tables.rs"
rustfmt --edition 2021 "$OUT/token.rs" "$OUT/keywords.rs" "$OUT/tables.rs"
echo "wrote $OUT/token.rs, $OUT/keywords.rs and $OUT/tables.rs"
python3 "$HERE/gen_errors.py" "$SRC" "$ROOT/crates/sqlite3/src/error.rs"
rustfmt --edition 2021 "$ROOT/crates/sqlite3/src/error.rs"
echo "wrote crates/sqlite3/src/error.rs"
cc -O1 -o "$WORK/jimsh" "$SRC/autosetup/jimsh0.c"
cat "$WORK/parse.h" "$SRC/src/vdbe.c" | "$WORK/jimsh" "$SRC/tool/mkopcodeh.tcl" > "$WORK/opcodes.h"
"$WORK/jimsh" "$SRC/tool/mkopcodec.tcl" "$WORK/opcodes.h" > "$WORK/opcodes.c"
python3 "$HERE/mkopcodes.py" "$WORK/opcodes.h" "$WORK/opcodes.c" > "$ROOT/crates/sqlite3/src/vdbe/opcodes.rs"
rustfmt --edition 2021 "$ROOT/crates/sqlite3/src/vdbe/opcodes.rs"
echo "wrote crates/sqlite3/src/vdbe/opcodes.rs"
