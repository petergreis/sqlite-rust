#!/bin/sh
# Regenerate the golden data that needs internal SQLite functions:
#
#   crates/sqlite3/tests/data/pcache.txt   (tools/golden/pcache_golden.c)
#   crates/sqlite3/tests/data/pager.txt    (tools/golden/pager_golden.c)
#   crates/sqlite3/tests/data/btree/*.db, btree.txt
#                                          (tools/golden/btree_golden.c)
#   crates/sqlite3/tests/data/btree_write.txt
#                                          (tools/golden/btree_write_golden.c)
#   crates/sqlite3/tests/data/btree_check.txt
#                                          (tools/golden/btree_check_golden.c)
#   crates/sqlite3/tests/data/vdbe_mem.txt (tools/golden/vdbe_mem_golden.c)
#   crates/sqlite3/tests/data/vdbe_prog.txt
#                                          (tools/golden/vdbe_prog_golden.c)
#   crates/sqlite3/tests/data/vdbe_exec.txt
#                                          (tools/golden/vdbe_exec_golden.c)
#   crates/sqlite3/tests/data/vdbe_db.txt  (tools/golden/vdbe_db_golden.c)
#   crates/sqlite3/tests/data/vdbe_api.txt (tools/golden/vdbe_api_golden.c)
#   crates/sqlite3/tests/data/vdbe_blob.txt
#                                          (tools/golden/vdbe_blob_golden.c)
#   crates/sqlite3/tests/data/parser.txt   (tools/golden/parser_golden.c,
#                                          from SQL in the source tree's
#                                          test scripts: needs the source
#                                          tree, or SQLITE_TESTS=DIR/test)
#   crates/sqlite3/tests/data/tree.txt     (tools/golden/tree_golden.c, from
#                                          the other test scripts and
#                                          tree_extra.sql; same needs)
#   crates/sqlite3/tests/data/schema.txt   (tools/golden/schema_golden.c,
#                                          from the remaining test scripts
#                                          and schema_extra.sql; same needs)
#   crates/sqlite3/tests/data/resolve.txt  (tools/golden/resolve_golden.c,
#                                          from the test scripts parser.txt
#                                          uses and resolve_extra.sql; same
#                                          needs)
#   crates/sqlite3/tests/data/code.txt     (tools/golden/code_golden.c,
#                                          from the test scripts parser.txt
#                                          uses and code_extra.sql; same
#                                          needs)
#   crates/sqlite3/tests/data/schema_files/*.db, schema_file.txt
#                                          (tools/golden/schema_file_golden.c)
#   crates/sqlite3/src/sql/builtins.rs     (tools/codegen/mkbuiltins.c)
#
# Each harness #includes the amalgamation (sqlite3.c), which makes the
# internal functions (sqlite3PcacheFetch, sqlite3PagerWrite, ...) callable.
#
# Usage:
#   tools/golden/run_amalgamation.sh ../sqlite-src-3540100
#       builds sqlite3.c from the source tree (./configure; make sqlite3.c,
#       which needs only a C compiler: the build uses its bundled jimsh),
#   tools/golden/run_amalgamation.sh --amalgamation DIR
#       uses DIR/sqlite3.c and DIR/sqlite3.h that already exist.
#
# Needs a C compiler.  Takes about a minute (mostly compiling sqlite3.c).
set -eu

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
data="$root/crates/sqlite3/tests/data"
cc=${CC:-cc}

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

if [ "${1:-}" = "--amalgamation" ]; then
    amal=$(cd "$2" && pwd)
else
    src=$(cd "${1:?usage: $0 SQLITE_SOURCE_DIR | --amalgamation DIR}" && pwd)
    echo "building the amalgamation from $src ..."
    cp -R "$src" "$work/src"
    (cd "$work/src" && ./configure --disable-tcl >/dev/null && make sqlite3.c >/dev/null)
    amal="$work/src"
fi

for h in pcache pager btree btree_write btree_check vdbe_mem vdbe_prog vdbe_exec vdbe_db; do
    echo "compiling ${h}_golden ..."
    $cc -O1 -w -I"$amal" "$here/${h}_golden.c" -o "$work/${h}_golden" -lm -lpthread
done
for h in vdbe_api vdbe_blob; do
    echo "compiling ${h}_golden ..."
    $cc -O1 -w -I"$amal" -DSQLITE_ENABLE_COLUMN_METADATA "$here/${h}_golden.c" \
        -o "$work/${h}_golden" -lm -lpthread
done

echo "pcache.txt ..."
"$work/pcache_golden" > "$data/pcache.txt"
echo "pager.txt ..."
mkdir "$work/scratch"
"$work/pager_golden" "$work/scratch" 300 > "$data/pager.txt"
echo "btree databases and btree.txt ..."
mkdir "$work/btree" "$work/scratch2"
"$work/btree_golden" gen "$work/btree"
cp "$work/btree/"*.db "$work/btree/"*-wal "$data/btree/"
(cd "$data/btree" && "$work/btree_golden" walk "$work/scratch2" \
    badcount.db legacy.db p1024_wal.db p4096.db p512_av.db p65536.db \
    p8192_res_incr.db) > "$data/btree.txt"
echo "btree_write.txt (300 scenarios) ..."
mkdir "$work/scratch3"
"$work/btree_write_golden" "$work/scratch3" 300 > "$data/btree_write.txt"
echo "btree_check.txt (400 damaged copies of each database) ..."
mkdir "$work/scratch4"
(cd "$data/btree" && "$work/btree_check_golden" "$work/scratch4" 400 \
    badcount.db legacy.db p1024_wal.db p4096.db p512_av.db p65536.db \
    p8192_res_incr.db) > "$data/btree_check.txt"
echo "vdbe_mem.txt ..."
"$work/vdbe_mem_golden" > "$data/vdbe_mem.txt"
echo "vdbe_prog.txt ..."
"$work/vdbe_prog_golden" > "$data/vdbe_prog.txt"
echo "vdbe_exec.txt ..."
"$work/vdbe_exec_golden" > "$data/vdbe_exec.txt"
echo "vdbe_db.txt (14 scenarios) ..."
mkdir "$work/scratch5"
"$work/vdbe_db_golden" "$work/scratch5" > "$data/vdbe_db.txt"
echo "vdbe_api.txt (6 scenarios) ..."
mkdir "$work/scratch6"
"$work/vdbe_api_golden" "$work/scratch6" > "$data/vdbe_api.txt"
if [ -n "${src:-}" ] || [ -n "${SQLITE_TESTS:-}" ]; then
    tests=${SQLITE_TESTS:-$src/test}
    echo "parser.txt (every third test script) ..."
    mkdir "$work/trace" "$work/scratch8"
    python3 "$here/trace_patch.py" "$amal/sqlite3.c" "$work/trace/sqlite3.c"
    cp "$amal/sqlite3.h" "$work/trace/"
    $cc -O1 -w -I"$work/trace" -DSQLITE_DEBUG "$here/parser_golden.c" \
        -o "$work/parser_golden" -lm -lpthread
    python3 "$here/sql_corpus.py" "$tests" 3 > "$work/corpus.txt"
    "$work/parser_golden" "$work/corpus.txt" "$work/scratch8" > "$data/parser.txt"
    echo "tree.txt (every third test script, from the second) ..."
    mkdir "$work/tree" "$work/scratch9"
    python3 "$here/tree_patch.py" "$amal/sqlite3.c" "$work/tree/sqlite3.c"
    cp "$amal/sqlite3.h" "$work/tree/"
    $cc -O1 -w -I"$work/tree" -DSQLITE_DEBUG -DSQLITE_ENABLE_TREETRACE \
        "$here/tree_golden.c" -o "$work/tree_golden" -lm -lpthread
    python3 "$here/sql_corpus.py" "$tests" 3 1 > "$work/tcorpus.txt"
    python3 "$here/tree_extra.py" "$here/tree_extra.sql" >> "$work/tcorpus.txt"
    "$work/tree_golden" "$work/tcorpus.txt" "$work/scratch9" > "$data/tree.txt"
    echo "schema.txt (every third test script, from the third) ..."
    mkdir "$work/schema" "$work/scratch10"
    python3 "$here/schema_patch.py" "$work/tree/sqlite3.c" "$work/schema/sqlite3.c"
    cp "$amal/sqlite3.h" "$work/schema/"
    $cc -O1 -w -I"$work/schema" -DSQLITE_DEBUG -DSQLITE_ENABLE_TREETRACE \
        "$here/schema_golden.c" -o "$work/schema_golden" -lm -lpthread
    python3 "$here/sql_corpus.py" "$tests" 3 2 > "$work/scorpus.txt"
    python3 "$here/schema_extra.py" "$here/schema_extra.sql" >> "$work/scorpus.txt"
    "$work/schema_golden" "$work/scorpus.txt" "$work/scratch10" > "$data/schema.txt"
    echo "resolve.txt (every third test script, from the first) ..."
    mkdir "$work/resolve" "$work/scratch12"
    python3 "$here/resolve_patch.py" "$work/schema/sqlite3.c" "$work/resolve/sqlite3.c"
    cp "$amal/sqlite3.h" "$work/resolve/"
    $cc -O1 -w -I"$work/resolve" -DSQLITE_DEBUG -DSQLITE_ENABLE_TREETRACE -DSQLITE_ENABLE_MATH_FUNCTIONS -DSQLITE_ENABLE_PERCENTILE \
        "$here/resolve_golden.c" -o "$work/resolve_golden" -lm -lpthread
    cp "$work/corpus.txt" "$work/rcorpus.txt"
    python3 "$here/resolve_extra.py" "$here/resolve_extra.sql" >> "$work/rcorpus.txt"
    "$work/resolve_golden" "$work/rcorpus.txt" "$work/scratch12" > "$data/resolve.txt"
    echo "code.txt (the test scripts of parser.txt and code_extra.sql) ..."
    mkdir "$work/scratch13" "$work/code"
    # (The schema build, but coding multi-row VALUES as C does.)
    python3 "$here/tree_patch.py" --keep-multivalues "$amal/sqlite3.c" "$work/code/tree.c"
    python3 "$here/schema_patch.py" "$work/code/tree.c" "$work/code/sqlite3.c"
    cp "$amal/sqlite3.h" "$work/code/"
    $cc -O1 -w -I"$work/code" -DSQLITE_DEBUG -DSQLITE_ENABLE_TREETRACE -DSQLITE_ENABLE_MATH_FUNCTIONS -DSQLITE_ENABLE_PERCENTILE \
        "$here/code_golden.c" -o "$work/code_golden" -lm -lpthread
    cp "$work/corpus.txt" "$work/ccorpus.txt"
    python3 "$here/code_extra.py" "$here/code_extra.sql" >> "$work/ccorpus.txt"
    "$work/code_golden" "$work/ccorpus.txt" "$work/scratch13" > "$data/code.txt"
else
    echo "parser.txt, tree.txt, schema.txt, resolve.txt, code.txt: skipped (need the source tree's test scripts)"
fi
echo "schema_files/*.db and schema_file.txt ..."
mkdir -p "$work/tree" "$work/schema" "$work/scratch11" "$data/schema_files"
[ -f "$work/tree/sqlite3.c" ] || python3 "$here/tree_patch.py" "$amal/sqlite3.c" "$work/tree/sqlite3.c"
[ -f "$work/schema/sqlite3.c" ] || python3 "$here/schema_patch.py" "$work/tree/sqlite3.c" "$work/schema/sqlite3.c"
cp "$amal/sqlite3.h" "$work/schema/"
$cc -O1 -w -I"$work/schema" -DSQLITE_DEBUG -DSQLITE_ENABLE_TREETRACE \
    "$here/schema_file_golden.c" -o "$work/schema_file_golden" -lm -lpthread
"$work/schema_file_golden" "$data/schema_files" "$work/scratch11" > "$data/schema_file.txt"
echo "src/sql/builtins.rs ..."
$cc -O1 -w -I"$amal" -DSQLITE_ENABLE_MATH_FUNCTIONS -DSQLITE_ENABLE_PERCENTILE "$root/tools/codegen/mkbuiltins.c" -o "$work/mkbuiltins" -lm -lpthread
"$work/mkbuiltins" > "$root/crates/sqlite3/src/sql/builtins.rs"
echo "vdbe_blob.txt (6 scenarios) ..."
mkdir "$work/scratch7"
"$work/vdbe_blob_golden" "$work/scratch7" > "$data/vdbe_blob.txt"
wc -l "$data/pcache.txt" "$data/pager.txt" "$data/btree.txt" \
    "$data/btree_write.txt" "$data/btree_check.txt" "$data/vdbe_mem.txt" \
    "$data/vdbe_prog.txt" "$data/vdbe_exec.txt" "$data/vdbe_db.txt" \
    "$data/vdbe_api.txt" "$data/vdbe_blob.txt"
