CREATE TABLE t1(a INTEGER PRIMARY KEY, b TEXT, c)
CREATE INDEX t1b ON t1(b)
CREATE TABLE t2(x, y)
CREATE TRIGGER tr1 AFTER INSERT ON t1 BEGIN INSERT INTO t2 VALUES(new.a, new.b); END
SELECT addr, opcode, p1, p2, p3, p4, p5, comment, subprog, nexec, ncycle FROM bytecode('SELECT 1')
SELECT * FROM bytecode('SELECT b FROM t1 WHERE b>?')
SELECT addr, opcode, p4, subprog FROM bytecode('INSERT INTO t1(b) VALUES(''x'')')
SELECT addr, opcode, p4, subprog FROM bytecode('INSERT INTO t1(b) VALUES(''x'')') WHERE subprog IS NULL
SELECT count(*), count(DISTINCT subprog) FROM bytecode('INSERT INTO t1(b) VALUES(''x'')')
SELECT rowid, addr FROM bytecode('SELECT 1') LIMIT 3
SELECT * FROM tables_used('SELECT * FROM t1, t2 WHERE b=y')
SELECT * FROM tables_used('INSERT INTO t1(b) VALUES(1)')
SELECT * FROM tables_used('INSERT INTO t1(b) VALUES(1)') WHERE subprog IS NULL
SELECT * FROM tables_used('SELECT b FROM t1 WHERE b=1')
SELECT * FROM tables_used('SELECT * FROM sqlite_schema')
SELECT * FROM bytecode('SELECT * FROM nosuch')
SELECT * FROM bytecode(NULL)
SELECT * FROM bytecode(12)
SELECT * FROM bytecode
SELECT * FROM tables_used
CREATE VIRTUAL TABLE b USING bytecode
SELECT opcode FROM bytecode('') LIMIT 1
SELECT opcode, p4 FROM bytecode('PRAGMA integrity_check') WHERE p4 IS NOT NULL
SELECT addr, opcode FROM bytecode('SELECT 1; SELECT 2')
WITH s(q) AS (VALUES('SELECT 1'),('SELECT 2')) SELECT q, count(*) FROM s, bytecode(s.q) GROUP BY q
SELECT x.opcode, y.name FROM bytecode('SELECT * FROM t1') x, tables_used('SELECT * FROM t1') y WHERE x.opcode='OpenRead'
