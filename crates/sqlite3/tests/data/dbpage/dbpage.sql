PRAGMA page_size=1024
CREATE TABLE t1(a INTEGER PRIMARY KEY, b TEXT)
WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM s WHERE i<40) INSERT INTO t1 SELECT i, printf('%.*c', 100+i, 'x') FROM s
CREATE INDEX t1b ON t1(b)
SELECT pgno, length(data), hex(substr(data, 1, 32)), schema FROM sqlite_dbpage ORDER BY pgno
SELECT pgno, hex(substr(data, 1, 16)) FROM sqlite_dbpage WHERE pgno=3
SELECT count(*) FROM sqlite_dbpage WHERE pgno=0
SELECT count(*) FROM sqlite_dbpage WHERE pgno=1000
SELECT pgno FROM sqlite_dbpage ORDER BY pgno DESC LIMIT 3
SELECT pgno FROM sqlite_dbpage('main') WHERE pgno<4
SELECT pgno FROM sqlite_dbpage('nosuch')
SELECT rowid, pgno FROM sqlite_dbpage WHERE rowid=2
ATTACH ':memory:' AS aux
CREATE TABLE aux.t2(x)
INSERT INTO aux.t2 VALUES(1),(2),(3)
CREATE TABLE aux.t3(x)
CREATE TABLE aux.t4(x)
CREATE TABLE aux.t5(x)
DROP TABLE aux.t5
SELECT pgno, schema, hex(substr(data, 101, 8)) FROM sqlite_dbpage('aux')
SELECT pgno, schema FROM sqlite_dbpage WHERE schema='aux'
SELECT count(*) FROM sqlite_dbpage WHERE schema='main'
SELECT count(*) FROM sqlite_dbpage s, pragma_database_list d WHERE s.schema=d.name
CREATE TABLE copy AS SELECT pgno, data FROM sqlite_dbpage
UPDATE sqlite_dbpage SET data=(SELECT data FROM sqlite_dbpage WHERE pgno=3) WHERE pgno=4
SELECT hex(substr(data, 1, 16)) FROM sqlite_dbpage WHERE pgno=4
PRAGMA integrity_check
UPDATE sqlite_dbpage SET data=(SELECT data FROM copy WHERE pgno=4) WHERE pgno=4
PRAGMA integrity_check
SELECT count(*) FROM t1
INSERT INTO sqlite_dbpage(pgno, data) VALUES(5, zeroblob(10))
INSERT INTO sqlite_dbpage(pgno, data) VALUES(0, zeroblob(1024))
INSERT INTO sqlite_dbpage(pgno, data, schema) VALUES(2, zeroblob(1024), 'nosuch')
DELETE FROM sqlite_dbpage WHERE pgno=2
UPDATE sqlite_dbpage SET pgno=pgno+1 WHERE pgno=2
SELECT max(pgno) FROM sqlite_dbpage
SELECT max(pgno) FROM sqlite_dbpage('aux')
BEGIN
INSERT INTO sqlite_dbpage(pgno, data, schema) VALUES(5, NULL, 'aux')
COMMIT
SELECT max(pgno) FROM sqlite_dbpage('aux')
PRAGMA aux.page_count
BEGIN
INSERT INTO sqlite_dbpage(pgno, data, schema) VALUES(4, NULL, 'aux')
ROLLBACK
SELECT max(pgno) FROM sqlite_dbpage('aux')
SAVEPOINT a
INSERT INTO sqlite_dbpage(pgno, data, schema) VALUES(3, NULL, 'aux')
ROLLBACK TO a
RELEASE a
SELECT max(pgno) FROM sqlite_dbpage('aux')
INSERT INTO sqlite_dbpage(pgno, data) SELECT pgno, data FROM copy WHERE pgno<=3
SELECT hex(substr(data, 1, 16)) FROM sqlite_dbpage WHERE pgno=3
PRAGMA writable_schema=ON
CREATE VIRTUAL TABLE temp.dp USING sqlite_dbpage
SELECT pgno FROM temp.dp WHERE pgno=1
CREATE TRIGGER tr AFTER INSERT ON t1 BEGIN SELECT * FROM sqlite_dbpage; END
CREATE VIEW v AS SELECT * FROM sqlite_dbpage
SELECT count(*) FROM v
