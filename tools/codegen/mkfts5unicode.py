#!/usr/bin/env python3
"""Copy the Unicode tables of ext/fts5/fts5_unicode2.c into
crates/sqlite3/src/ext/fts5/unicode_tables.rs.

Usage: mkfts5unicode.py <sqlite-src>/ext/fts5/fts5_unicode2.c <out.rs>
"""
import re
import sys

src = open(sys.argv[1]).read()


def arr(name):
    m = re.search(r'\b' + name + r'\[\]\s*=\s*\{(.*?)\};', src, re.S)
    return re.sub(r'/\*.*?\*/', '', m.group(1), flags=re.S)


def nums(name):
    return [int(x, 0) for x in re.findall(r'0x[0-9a-fA-F]+|\d+', arr(name))]


dia = nums('aDia')
chars = []
for tok in arr('aChar').split(','):
    tok = tok.strip()
    if not tok:
        continue
    c = re.search(r"'(.*?)'", tok).group(1)
    v = 0 if c == '\\0' else ord(c)
    if '|HIBIT' in tok:
        v |= 0x80
    chars.append(v)
ent = re.findall(r'\{(\d+),\s*(\d+),\s*(\d+)\}', arr('aEntry'))
assert len(dia) == len(chars)


def fmt(name, ty, xs, per=12):
    lines = ['    ' + ', '.join(str(x) for x in xs[i:i + per]) + ','
             for i in range(0, len(xs), per)]
    return f"pub(super) static {name}: [{ty}; {len(xs)}] = [\n" + '\n'.join(lines) + "\n];\n"


out = ["//! The Unicode tables of `fts5_unicode2.c` (made by C's",
       "//! `mkfts5unicode` script), copied by `tools/codegen/mkfts5unicode.py`.\n",
       "#![allow(clippy::unreadable_literal)]\n",
       "/// `aDia` of `fts5_remove_diacritic`\n" + fmt('DIA', 'u16', dia),
       "/// `aChar` of `fts5_remove_diacritic`\n" + fmt('DIA_CHAR', 'u8', chars),
       "/// `aEntry` of `sqlite3Fts5UnicodeFold`: code, flags and range.\n"
       + f"pub(super) static FOLD_ENTRY: [(u16, u8, u8); {len(ent)}] = [\n"
       + '\n'.join('    (' + ', '.join(e) + '),' for e in ent) + "\n];\n",
       "/// `aiOff` of `sqlite3Fts5UnicodeFold`\n" + fmt('FOLD_OFF', 'u16', nums('aiOff')),
       "/// `aFts5UnicodeBlock`\n" + fmt('BLOCK', 'u16', nums('aFts5UnicodeBlock')),
       "/// `aFts5UnicodeMap`\n" + fmt('MAP', 'u16', nums('aFts5UnicodeMap')),
       "/// `aFts5UnicodeData`\n" + fmt('DATA', 'u16', nums('aFts5UnicodeData'))]
open(sys.argv[2], 'w').write('\n'.join(out))
