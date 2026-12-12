"""Cut a log to at most CAP bytes at a frame boundary, marking the cut
with '!', and gzip it:  python3 cap.py CAP IN.log OUT.log.gz"""
import gzip, sys

def frames(data):
    pos = 0
    while pos < len(data):
        start = pos
        pos += 1
        e = data.index(b"\n", pos); n = int(data[pos:e]); pos = e + 1
        for _ in range(n):
            e = data.index(b"\n", pos); ln = int(data[pos:e]); pos = e + 1 + ln
        yield start, pos

cap = int(sys.argv[1])
data = open(sys.argv[2], "rb").read()
end = 0
cut = False
try:
    for s, e in frames(data):
        if e > cap:
            cut = True
            break
        end = e
except ValueError:
    cut = True
out = data[:end] + (b"!" if cut else b"")
with gzip.GzipFile(sys.argv[3], "wb", 9, mtime=0) as g:
    g.write(out)
