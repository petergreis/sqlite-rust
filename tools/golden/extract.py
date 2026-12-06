#!/usr/bin/env python3
"""Cut the C functions that the golden-data harness needs out of the SQLite
source tree, so they can be compiled on their own, without the amalgamation
or TCL.

usage: extract.py SQLITE_SRC_DIR OUT_DIR

Writes OUT_DIR/extracted_util.c, extracted_tokenize.c, extracted_complete.c,
extracted_utf.c, extracted_bitvec.c, extracted_random.c and
extracted_tables.c.  Each region is located by text markers rather than line
numbers, so small upstream edits do not break the extraction.
"""
import os
import sys

# Fixes for upstream bugs, applied to the C source before it is compiled,
# so the golden data reflects the corrected behaviour that the Rust port
# implements.  Each entry: (file, old text, new text, explanation).  See
# upstream/README.md.
UPSTREAM_FIXES = [
    (
        "src/printf.c",
        "          bufpt[0] = 0;\n          bufpt = zExtra;\n          break;",
        "          zOut[length] = 0;\n          bufpt = zExtra;\n          break;",
        "padded float in a too-small fixed buffer left a NUL inside the field",
    ),
]


def region(text, start, end, include_end=False):
    a = text.index(start)
    b = text.index(end, a)
    if include_end:
        b += len(end)
    return text[a:b]


def function(text, signature):
    """From the line that starts `signature` through the first line that is
    exactly '}'."""
    a = text.index(signature)
    b = text.index("\n}\n", a) + 3
    return text[a:b]


def main():
    src, out = sys.argv[1], sys.argv[2]
    os.makedirs(out, exist_ok=True)
    def rd(p):
        text = open(os.path.join(src, p), encoding="utf-8").read()
        for f, old, new, why in UPSTREAM_FIXES:
            if f == p:
                if text.count(old) != 1:
                    sys.exit(f"upstream fix for {p} no longer applies: {why}")
                text = text.replace(old, new)
        return text

    util = rd("src/util.c")
    parts = [
        region(util, "int sqlite3_stricmp(", "#if !defined(SQLITE_DISABLE_INTRINSIC)"),
        region(util, "#if !defined(SQLITE_DISABLE_INTRINSIC)", "/*\n** Translate a single byte of Hex"),
        function(util, "u8 sqlite3HexToInt("),
        region(util, "int sqlite3AddInt64(", "/*\n** Add a new name/number pair to a VList"),
    ]
    open(os.path.join(out, "extracted_util.c"), "w").write("\n".join(parts))

    glob = rd("src/global.c")
    tables = region(glob, "const unsigned char sqlite3UpperToLower[]", "/* All of the upper-to-lower")
    tables += "};\n"
    tables += region(glob, "const unsigned char sqlite3CtypeMap[256]", "};", include_end=True) + "\n"
    open(os.path.join(out, "extracted_tables.c"), "w").write(tables)

    tok = rd("src/tokenize.c")
    t = region(tok, "#define CC_X", "/*\n** Run the parser on the given SQL string.")
    open(os.path.join(out, "extracted_tokenize.c"), "w").write(t)

    comp = rd("src/complete.c")
    c = region(comp, "#define tkSEMI", "#ifndef SQLITE_OMIT_UTF16\n/*\n** This routine is the same as the sqlite3_complete()")
    open(os.path.join(out, "extracted_complete.c"), "w").write(c)

    utf = rd("src/utf.c")
    u = [
        region(utf, "static const unsigned char sqlite3Utf8Trans1[]", "/*\n** If the TRANSLATE_TRACE macro"),
        function(utf, "int sqlite3Utf8CharLen("),
        function(utf, "int sqlite3Utf16ByteLen("),
    ]
    open(os.path.join(out, "extracted_utf.c"), "w").write("\n".join(u))

    bv = rd("src/bitvec.c")
    open(os.path.join(out, "extracted_bitvec.c"), "w").write(
        region(bv, "/* Size of the Bitvec structure in bytes. */", "#endif /* SQLITE_UNTESTABLE */", include_end=True)
    )

    pf = rd("src/printf.c")
    body = region(pf, "#define etRADIX", "void sqlite3RecordErrorByteOffset(")
    # %T and %S need parser structures; the harness does not test them.
    a = body.index("      case etTOKEN: {")
    b = body.index("      default: {", a)
    body = body[:a] + body[b:]
    parts = [
        body,
        region(pf, "int sqlite3StrAccumEnlarge(", "/*\n** Print into memory obtained from sqliteMalloc().  Use the internal"),
        region(pf, "char *sqlite3_vmprintf(", "/* Maximum size of an sqlite3_log() message. */"),
        function(pf, "void sqlite3_str_appendf("),
    ]
    open(os.path.join(out, "extracted_printf.c"), "w").write("\n".join(parts))

    hs = rd("src/hash.c")
    open(os.path.join(out, "extracted_hash.c"), "w").write(hs[hs.index("/* Turn bulk memory into a hash table"):])
    open(os.path.join(out, "hash.h"), "w").write(rd("src/hash.h"))

    ml = rd("src/malloc.c")
    st = rd("src/status.c")
    parts = [
        region(ml, "int sqlite3_release_memory(", "/*\n** TRUE if p is a lookaside memory allocation from db"),
        function(ml, "int sqlite3MallocSize("),
        function(ml, "void sqlite3_free(void *p)"),
        function(ml, "void *sqlite3Realloc("),
        region(st, "#if SQLITE_PTRSIZE>4", "/*\n** Return the number of LookasideSlot elements"),
    ]
    open(os.path.join(out, "extracted_malloc.c"), "w").write("\n".join(parts))

    rnd = rd("src/random.c")
    open(os.path.join(out, "extracted_random.c"), "w").write(
        region(rnd, "static SQLITE_WSD struct sqlite3PrngType {", "#ifndef SQLITE_UNTESTABLE")
    )


if __name__ == "__main__":
    main()
