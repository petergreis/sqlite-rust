#!/usr/bin/env python3
"""Compare speedtest1 outputs: C runs and port runs (each test's fastest
time over the runs), as a table of times and ratios.

usage: compare.py --c c1.txt [c2.txt ...] --port p1.txt [p2.txt ...]
"""
import re, sys

def parse(path):
    out, tset = {}, ''
    for line in open(path, errors='replace'):
        m = re.match(r'\s+Begin testset "([^"]+)"', line)
        if m:
            tset = m.group(1)
            continue
        m = re.match(r'\s*(\d+) - (.*?)\.*\s+([\d.]+)s\s*$', line)
        if m:
            out[(tset, int(m.group(1)), m.group(2).rstrip('.'))] = float(m.group(3))
        m = re.match(r'\s+TOTAL\.*\s+([\d.]+)s', line)
        if m:
            out[('', 9999, 'TOTAL')] = float(m.group(1))
    return out

def best(paths):
    runs = [parse(p) for p in paths]
    keys = [k for k in runs[0]]
    return keys, {k: min(r.get(k, float('inf')) for r in runs) for k in keys}

args = sys.argv[1:]
i = args.index('--port')
keys, c = best(args[1:i])
_, p = best(args[i+1:])
print(f"{'testset':<12}{'test':<64}{'C (s)':>9}{'port (s)':>10}{'ratio':>8}")
for k in keys:
    if k not in p:
        continue
    ratio = p[k] / c[k] if c[k] > 0 else float('nan')
    name = k[2][:62]
    print(f"{k[0]:<12}{name:<64}{c[k]:>9.3f}{p[k]:>10.3f}{ratio:>8.2f}")
