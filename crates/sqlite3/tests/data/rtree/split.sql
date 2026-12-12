CREATE VIRTUAL TABLE r USING rtree(id, x0, x1, y0, y1)
WITH RECURSIVE c(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM c WHERE i<2000) INSERT INTO r SELECT i, (i*37)%1000, (i*37)%1000 + (i%13), (i*91)%1000, (i*91)%1000 + (i%7) FROM c
SELECT rtreecheck('r')
SELECT rtreedepth(data) FROM r_node WHERE nodeno=1
SELECT count(*), sum(id), min(x0), max(y1) FROM r
SELECT count(*) FROM r WHERE x0 >= 100 AND x1 <= 300 AND y0 > 500
SELECT group_concat(id) FROM (SELECT id FROM r WHERE x0 BETWEEN 10 AND 40 AND y0 < 300 ORDER BY id)
SELECT count(*), sum(nodeno), md5 FROM (SELECT nodeno, 0 AS md5 FROM r_node)
SELECT sum(length(data)), count(*) FROM r_node
SELECT hex(data) FROM r_node ORDER BY nodeno LIMIT 3
SELECT * FROM r_parent ORDER BY nodeno LIMIT 20
DELETE FROM r WHERE id % 3 = 0
SELECT rtreecheck('r')
SELECT count(*), sum(id) FROM r
SELECT hex(data) FROM r_node ORDER BY nodeno LIMIT 3
SELECT count(*) FROM r WHERE x0 >= 100 AND x1 <= 300 AND y0 > 500
DELETE FROM r WHERE id % 5 <> 1
SELECT rtreecheck('r')
SELECT rtreedepth(data) FROM r_node WHERE nodeno=1
SELECT * FROM r_parent ORDER BY nodeno
SELECT group_concat(id) FROM r
UPDATE r SET x1 = x1 + 1000 WHERE id < 500
SELECT rtreecheck('r'), count(*) FROM r WHERE x1 > 1000
BEGIN
INSERT INTO r VALUES(100000, 1,2,3,4)
SAVEPOINT a
INSERT INTO r VALUES(100001, 1,2,3,4)
ROLLBACK TO a
COMMIT
SELECT * FROM r WHERE id >= 100000
SELECT * FROM r WHERE id = 100000.0
SELECT * FROM r WHERE id = '100000'
SELECT count(*) FROM r WHERE x0 > 'abc'
SELECT count(*) FROM r WHERE x0 < 'abc'
SELECT count(*) FROM r WHERE x0 = NULL
SELECT count(*) FROM r WHERE x0 > 1e300
EXPLAIN QUERY PLAN SELECT * FROM r WHERE x0 > 5 AND y1 < 7
EXPLAIN QUERY PLAN SELECT * FROM r WHERE id = 5
