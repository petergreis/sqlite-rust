CREATE VIRTUAL TABLE a USING rtree_i32(id, x0, x1)
WITH RECURSIVE c(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM c WHERE i<500) INSERT INTO a SELECT i, i*1000003 % 9973 - 5000, i*1000003 % 9973 - 5000 + i FROM c
SELECT rtreecheck('a'), count(*) FROM a WHERE x0 < 0
SELECT hex(data) FROM a_node ORDER BY nodeno LIMIT 2
CREATE VIRTUAL TABLE b USING rtree(id, a0,a1,b0,b1,c0,c1,d0,d1,e0,e1)
WITH RECURSIVE c(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM c WHERE i<300) INSERT INTO b SELECT i, i*0.1, i*0.1+0.3333333, i%17, i%17+1.7, -i, -i+0.1, i*i, i*i+1, 1e10/i, 1e10/i+1 FROM c
SELECT rtreecheck('b')
SELECT * FROM b WHERE id IN (1, 7, 299)
SELECT count(*) FROM b WHERE e0 > 1e8 AND c1 < -10
SELECT hex(data) FROM b_node ORDER BY nodeno LIMIT 2
INSERT INTO b VALUES(1000, 0.1, 0.1, 1e39, 1e39, -1e39, 1e39, 0, 0, 0, 0)
SELECT * FROM b WHERE id = 1000
INSERT INTO a VALUES(1000, 3000000000, 4000000000)
SELECT * FROM a WHERE id = 1000
INSERT INTO a VALUES(1001, 'x', 'y')
SELECT * FROM a WHERE id = 1001
INSERT INTO a VALUES(NULL, NULL, NULL)
SELECT * FROM a WHERE id > 1001
CREATE VIRTUAL TABLE c USING rtree(id, x0 integer, x1 [some type])
SELECT sql FROM sqlite_master WHERE name = 'c'
PRAGMA table_info(c)
CREATE VIRTUAL TABLE temp.d USING rtree(id, x, y)
INSERT INTO d VALUES(1,2,3)
SELECT * FROM temp.d
SELECT name FROM sqlite_temp_master
INSERT INTO c_node VALUES(5, x'00')
CREATE TABLE e(x)
PRAGMA quick_check
SELECT rtreecheck('main', 'c')
SELECT rtreecheck('e')
SELECT rtreecheck('nosuch')
SELECT rtreecheck()
SELECT rtreedepth(5)
SELECT rtreenode(1, x'0000000100000000000000050000803f00000040')
