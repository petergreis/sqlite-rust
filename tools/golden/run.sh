#!/bin/sh
# Regenerate the golden test data in crates/sqlite3/tests/data from the C
# sources of SQLite.
#
# usage: tools/golden/run.sh PATH/TO/sqlite-src-3540100
#
# Needs a C compiler and python3.  Builds lemon and mkkeywordhash from the
# SQLite tree to produce parse.h and keywordhash.h, cuts the needed C
# functions out of the sources (extract.py), compiles golden.c against them
# and runs it.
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
# yyFallback[] from the generated parser
sed -n '/^static const YYCODETYPE yyFallback\[\] = {/,/^};/p' "$WORK/parse.c" \
  | sed 's/YYCODETYPE/unsigned char/' > "$WORK/fallback.h"
python3 "$HERE/extract.py" "$SRC" "$WORK"
# -DNDEBUG: compare against release-build behaviour (asserts off), as shipped.
cc -O1 -w -DNDEBUG -I"$WORK" -o "$WORK/golden" "$HERE/golden.c" -lm
cc -O1 -w -DNDEBUG -I"$WORK" -o "$WORK/golden_malloc" "$HERE/golden_malloc.c"
mkdir -p "$ROOT/crates/sqlite3/tests/data"
"$WORK/golden" "$ROOT/crates/sqlite3/tests/data"
"$WORK/golden_malloc" "$ROOT/crates/sqlite3/tests/data"
echo "golden data written to crates/sqlite3/tests/data"
