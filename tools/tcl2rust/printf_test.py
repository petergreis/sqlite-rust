#!/usr/bin/env python3
"""Convert test/printf.test into crates/sqlite3/tests/generated/printf_cases.rs.

usage: printf_test.py PATH/TO/printf.test OUT.rs

Each `do_test NAME {HELPER ARGS...} EXPECTED` whose helper is one of the
test1.c printf commands becomes one row in a Rust table.  Tests that need
anything else (variables, loops, SQL, malloc fault injection) are listed in
the generated file with the reason they were skipped; tcl_printf.rs ports
the ones that can be done by hand.
"""
import re
import sys

from tcl import parse_commands

HELPERS = {
    "sqlite3_mprintf_int": "Int",
    "sqlite3_mprintf_int64": "Int64",
    "sqlite3_mprintf_long": "Long",
    "sqlite3_mprintf_str": "Str",
    "sqlite3_snprintf_str": "SnStr",
    "sqlite3_mprintf_double": "Double",
    "sqlite3_mprintf_scaled": "Scaled",
    "sqlite3_mprintf_stronly": "StrOnly",
    "sqlite3_mprintf_hexdouble": "HexDouble",
    "sqlite3_snprintf_int": "SnInt",
    "sqlite3_mprintf_z_test": "ZTest",
}


class Skip(Exception):
    pass


def tcl_int(s):
    """Tcl_GetInt: decimal or 0x hex, optional sign; values up to 2^32-1
    wrap to 32-bit signed.  Leading-zero octal is ambiguous between TCL
    versions, so it is refused."""
    t = s.strip()
    m = re.fullmatch(r"([+-]?)(0[xX][0-9a-fA-F]+|[0-9]+)", t)
    if not m:
        raise Skip(f"not an integer: {s!r}")
    digits = m.group(2)
    if len(digits) > 1 and digits[0] == "0" and digits[1] not in "xX":
        raise Skip(f"octal-looking integer {s!r}")
    v = int(digits, 0)
    if m.group(1) == "-":
        v = -v
    if v < -(2**31) or v > 2**32 - 1:
        raise Skip(f"integer out of range for Tcl_GetInt: {s!r}")
    if v >= 2**31:
        v -= 2**32
    return v


def tcl_double(s):
    try:
        return float(s)
    except ValueError:
        raise Skip(f"not a double: {s!r}")


def atoi64(s):
    """sqlite3Atoi64 as used by sqlite3_mprintf_int64: any non-zero return is
    a TCL error."""
    t = s.strip(" \t\n\r\f\v")
    m = re.fullmatch(r"([+-]?)([0-9]+)", t)
    if not m:
        raise Skip(f"not a 64-bit integer: {s!r}")
    v = int(m.group(2))
    if m.group(1) == "-":
        v = -v
    if not -(2**63) <= v <= 2**63 - 1:
        raise Skip(f"64-bit overflow: {s!r}")
    return v


def c_atoi(s):
    m = re.match(r"\s*([+-]?[0-9]+)", s)
    return int(m.group(1)) if m else 0


def rust_bytes(s):
    """A TCL string as a Rust byte-string literal (UTF-8; NUL as C0 80, which
    is how TCL passes it to C)."""
    b = s.encode("utf-8").replace(b"\x00", b"\xc0\x80")
    out = []
    for c in b:
        if c == 0x22:
            out.append('\\"')
        elif c == 0x5C:
            out.append("\\\\")
        elif 0x20 <= c < 0x7F:
            out.append(chr(c))
        else:
            out.append(f"\\x{c:02x}")
    return 'b"' + "".join(out) + '"'


def rust_str(s):
    out = []
    for ch in s:
        o = ord(ch)
        if ch == '"':
            out.append('\\"')
        elif ch == "\\":
            out.append("\\\\")
        elif 0x20 <= o < 0x7F:
            out.append(ch)
        else:
            out.append(f"\\u{{{o:x}}}")
    return '"' + "".join(out) + '"'


def rust_f64(x):
    import struct

    bits = struct.unpack("<Q", struct.pack("<d", x))[0]
    return f"0x{bits:016x}"  # f64 bits (from_bits is not const before Rust 1.83)


def convert_call(words):
    name = words[0].text
    kind = HELPERS.get(name)
    if kind is None:
        raise Skip(f"uses {name}")
    a = [w.text for w in words[1:]]
    if kind in ("Int", "Int64", "Long"):
        if len(a) != 4:
            raise Skip("wrong # args")
        conv = atoi64 if kind == "Int64" else tcl_int
        vals = [conv(x) for x in a[1:]]
        return f"Call::{kind}({rust_bytes(a[0])}, [{', '.join(str(v) for v in vals)}])"
    if kind == "Str":
        if len(a) not in (3, 4):
            raise Skip("wrong # args")
        s = rust_bytes(a[3]) if len(a) == 4 else None
        return f"Call::Str({rust_bytes(a[0])}, {tcl_int(a[1])}, {tcl_int(a[2])}, {'Some(' + s + ')' if s else 'None'})"
    if kind == "SnStr":
        if len(a) not in (4, 5):
            raise Skip("wrong # args")
        n = tcl_int(a[0])
        if n < 0:
            raise Skip("negative size")
        s = rust_bytes(a[4]) if len(a) == 5 else None
        return (f"Call::SnStr({n}, {rust_bytes(a[1])}, {tcl_int(a[2])}, {tcl_int(a[3])}, "
                f"{'Some(' + s + ')' if s else 'None'})")
    if kind == "Double":
        if len(a) != 4:
            raise Skip("wrong # args")
        return f"Call::Double({rust_bytes(a[0])}, {tcl_int(a[1])}, {tcl_int(a[2])}, {rust_f64(tcl_double(a[3]))})"
    if kind == "Scaled":
        if len(a) != 3:
            raise Skip("wrong # args")
        return f"Call::Scaled({rust_bytes(a[0])}, {rust_f64(tcl_double(a[1]))}, {rust_f64(tcl_double(a[2]))})"
    if kind == "StrOnly":
        if len(a) != 2:
            raise Skip("wrong # args")
        return f"Call::StrOnly({rust_bytes(a[0])}, {rust_bytes(a[1])})"
    if kind == "HexDouble":
        if len(a) != 2 or not re.fullmatch(r"[0-9a-fA-F]{16}", a[1]):
            raise Skip("bad hexdouble")
        return f"Call::HexDouble({rust_bytes(a[0])}, 0x{a[1].lower()})"
    if kind == "SnInt":
        if len(a) != 3:
            raise Skip("wrong # args")
        return f"Call::SnInt({c_atoi(a[0])}, {rust_bytes(a[1])}, {c_atoi(a[2])})"
    if kind == "ZTest":
        return f"Call::ZTest({rust_bytes(a[0])}, &[{', '.join(rust_bytes(x) for x in a[1:])}])"
    raise Skip("unhandled")


def convert_expect(w):
    if w.dynamic:
        raise Skip("expected value uses variables or commands")
    e = w.text
    if re.fullmatch(r"[~#]?/.*/", e):
        if e[0] != "/":
            raise Skip("negated or numeric pattern")
        pat = e[1:-1]
        if re.search(r"[\[\]()*+?^$|\\{}#]", pat):
            raise Skip("regular expression too complex for the test helper")
        return f"Expect::Like({rust_str(pat)})"
    if re.fullmatch(r"~?\*.*\*", e):
        raise Skip("glob pattern")
    return f"Expect::Exact({rust_str(e)})"


def walk(cmds, cases, skipped, note=""):
    for line, words in cmds:
        if not words:
            continue
        head = words[0].text
        if head == "if" and len(words) == 3 and words[2].braced:
            walk(parse_commands(words[2].text), cases, skipped, note=f"(inside `if {words[1].text}`)")
            continue
        if head in ("do_test",) and len(words) == 4:
            name = words[1]
            if name.dynamic:
                skipped.append((f"line {line}", "test name built in a loop (ported by hand)"))
                continue
            try:
                body = parse_commands(words[2].text)
                if len(body) != 1:
                    raise Skip("body has several commands")
                bw = body[0][1]
                if any(w.dynamic for w in bw):
                    raise Skip("body uses variables or commands")
                call = convert_call(bw)
                expect = convert_expect(words[3])
                cases.append((name.text, call, expect, note))
            except Skip as e:
                skipped.append((name.text, str(e)))
            continue
        if head.startswith("do_") and len(words) > 1:
            skipped.append((words[1].text, f"{head} (needs the SQL engine)"))
            continue
        if head in ("for", "foreach", "while"):
            skipped.append((f"line {line}", f"`{head}` loop (ported by hand where possible)"))


def main():
    src, out = sys.argv[1], sys.argv[2]
    text = open(src, encoding="utf-8").read()
    cases, skipped = [], []
    walk(parse_commands(text), cases, skipped)
    o = [
        "// Generated from test/printf.test by tools/tcl2rust/printf_test.py.  Do not edit.",
        "//",
        f"// {len(cases)} tests converted.  Not converted:",
    ]
    for n, why in skipped:
        o.append(f"//   {n}: {why}")
    o.append("")
    o.append("use super::{Call, Case, Expect};")
    o.append("")
    o.append("pub const CASES: &[Case] = &[")
    for name, call, expect, note in cases:
        c = f"  // {note}\n" if note else ""
        o.append(f'{c}    Case {{ name: "{name}", call: {call}, expect: {expect} }},')
    o.append("];")
    open(out, "w").write("\n".join(o) + "\n")
    print(f"{len(cases)} converted, {len(skipped)} skipped")
    for n, why in skipped:
        print(f"  skipped {n}: {why}")


if __name__ == "__main__":
    main()
