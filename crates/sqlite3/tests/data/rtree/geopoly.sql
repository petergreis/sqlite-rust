SELECT geopoly_json('[[0,0],[1,0],[1,1],[0,1],[0,0]]')
SELECT hex(geopoly_blob('[[0,0],[1,0],[1,1],[0,1],[0,0]]'))
SELECT geopoly_json(geopoly_blob(' [ [ 0.5 , -1e2 ] , [1.25,0],[1,1],[0,1],[0.5,-1e2] ] '))
SELECT geopoly_json('[[0,0],[1,0],[1,1],[0,1]]')
SELECT geopoly_json('[[0,0],[1,0],[1,1],[0,0]]')
SELECT geopoly_json('[[0,0],[1,0,5],[1,1],[0,1],[0,0]]')
SELECT geopoly_json('[[0,0],[1],[1,1],[0,1],[0,0]]')
SELECT geopoly_json('[[00,0],[1,0],[1,1],[0,1],[00,0]]')
SELECT geopoly_json('[[-.5,0],[1,0],[1,1],[0,1],[-.5,0]]')
SELECT geopoly_json('[[1e5e3,0],[1,0],[1,1],[0,1],[0,0]]')
SELECT geopoly_json('[[0.,0],[1,0],[1,1],[0,1],[0.,0]]')
SELECT geopoly_json('[[0,0],[1,0],[1,1],[0,1],[0,0]] x')
SELECT geopoly_json('hello'), geopoly_json(5), geopoly_json(NULL), geopoly_json(x'0102')
SELECT geopoly_area('[[0,0],[1,0],[1,1],[0,1],[0,0]]'), geopoly_area('[[0,0],[0,1],[1,1],[1,0],[0,0]]')
SELECT geopoly_json(geopoly_ccw('[[0,0],[0,1],[1,1],[1,0],[0,0]]'))
SELECT geopoly_svg('[[0,0],[1,0],[1,1],[0,1],[0,0]]', 'style="fill:red"', '', NULL)
SELECT geopoly_json(geopoly_xform('[[0,0],[1,0],[1,1],[0,1],[0,0]]', 2, 0.5, 0.25, 3, 10, -7.3))
SELECT geopoly_json(geopoly_regular(100, 100, 40, 7))
SELECT geopoly_json(geopoly_regular(1, 1, 1, 2)), geopoly_regular(1,1,0,5)
SELECT length(geopoly_regular(0,0,1,5000))
SELECT geopoly_json(geopoly_bbox('[[0,0],[3,-1],[5,7],[-2,1],[0,0]]'))
SELECT geopoly_contains_point('[[0,0],[4,0],[4,4],[0,4],[0,0]]', 2, 2), geopoly_contains_point('[[0,0],[4,0],[4,4],[0,4],[0,0]]', 4, 2), geopoly_contains_point('[[0,0],[4,0],[4,4],[0,4],[0,0]]', 5, 2), geopoly_contains_point('[[0,0],[4,0],[4,4],[0,4],[0,0]]', 0, 0)
SELECT geopoly_overlap('[[0,0],[4,0],[4,4],[0,4],[0,0]]', '[[1,1],[2,1],[2,2],[1,2],[1,1]]')
SELECT geopoly_overlap('[[1,1],[2,1],[2,2],[1,2],[1,1]]', '[[0,0],[4,0],[4,4],[0,4],[0,0]]')
SELECT geopoly_overlap('[[0,0],[4,0],[4,4],[0,4],[0,0]]', '[[0,0],[4,0],[4,4],[0,4],[0,0]]')
SELECT geopoly_overlap('[[0,0],[4,0],[4,4],[0,4],[0,0]]', '[[3,3],[6,3],[6,6],[3,6],[3,3]]')
SELECT geopoly_overlap('[[0,0],[4,0],[4,4],[0,4],[0,0]]', '[[5,5],[6,5],[6,6],[5,6],[5,5]]')
SELECT geopoly_within('[[1,1],[2,1],[2,2],[1,2],[1,1]]', '[[0,0],[4,0],[4,4],[0,4],[0,0]]'), geopoly_within('[[0,0],[4,0],[4,4],[0,4],[0,0]]', '[[1,1],[2,1],[2,2],[1,2],[1,1]]'), geopoly_within('[[0,0],[4,0],[4,4],[0,4],[0,0]]','[[0,0],[4,0],[4,4],[0,4],[0,0]]')
SELECT geopoly_overlap(geopoly_regular(0,0,10,50), geopoly_regular(5,3,7,33)), geopoly_overlap(geopoly_regular(0,0,10,50), geopoly_regular(1,1,3,9)), geopoly_overlap(geopoly_regular(0,0,10,13), geopoly_regular(30,1,3,9))
SELECT geopoly_debug(1)
CREATE VIRTUAL TABLE g USING geopoly(a, b)
SELECT sql FROM sqlite_master ORDER BY name
WITH RECURSIVE c(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM c WHERE i<300) INSERT INTO g(_shape, a, b) SELECT geopoly_regular((i*37)%100, (i*91)%100, 1+(i%5), 3+(i%7)), i, 'x'||i FROM c
SELECT rtreecheck('g')
SELECT count(*), sum(rowid) FROM g
SELECT rowid, a, b, geopoly_json(_shape) FROM g WHERE rowid = 7
SELECT group_concat(rowid) FROM (SELECT rowid FROM g WHERE geopoly_overlap(_shape, geopoly_regular(50,50,8,20)) ORDER BY rowid)
SELECT group_concat(rowid) FROM (SELECT rowid FROM g WHERE geopoly_within(_shape, geopoly_regular(50,50,15,20)) ORDER BY rowid)
SELECT count(*) FROM g WHERE geopoly_within(_shape, geopoly_regular(50,50,15,20)) = 2
EXPLAIN QUERY PLAN SELECT rowid FROM g WHERE geopoly_overlap(_shape, geopoly_regular(50,50,8,20))
EXPLAIN QUERY PLAN SELECT rowid FROM g WHERE geopoly_within(_shape, '[[0,0],[1,0],[1,1],[0,0]]')
EXPLAIN QUERY PLAN SELECT rowid FROM g WHERE rowid = 5
EXPLAIN QUERY PLAN SELECT rowid FROM g
SELECT hex(data) FROM g_node ORDER BY nodeno LIMIT 2
SELECT rowid, nodeno, hex(a0), a1, a2 FROM g_rowid ORDER BY rowid LIMIT 3
UPDATE g SET a = a + 1000 WHERE rowid < 5
SELECT rowid, a, b FROM g WHERE rowid < 6
UPDATE g SET _shape = geopoly_xform(_shape, 1, 0, 0, 1, 100, 100) WHERE rowid % 10 = 0
SELECT rtreecheck('g'), count(*) FROM g WHERE geopoly_overlap(_shape, '[[95,95],[220,95],[220,220],[95,220],[95,95]]')
UPDATE g SET rowid = rowid + 10000 WHERE rowid % 7 = 0
SELECT rtreecheck('g'), count(*), sum(rowid) FROM g
DELETE FROM g WHERE rowid % 3 = 1
SELECT rtreecheck('g'), count(*), sum(rowid) FROM g
INSERT INTO g(_shape) VALUES('not a polygon')
INSERT INTO g(_shape) VALUES(5)
INSERT INTO g(_shape) VALUES('[[0,0],[1,0]]')
INSERT INTO g(rowid, _shape) VALUES(2, '[[0,0],[1,0],[1,1],[0,0]]')
INSERT OR REPLACE INTO g(rowid, _shape) VALUES(2, '[[0,0],[1,0],[1,1],[0,0]]')
SELECT rowid, geopoly_json(_shape), a FROM g WHERE rowid = 2
SELECT rowid, typeof(_shape), geopoly_json(_shape) FROM g WHERE rowid > 20000
SELECT geopoly_json(geopoly_group_bbox(_shape)) FROM g
SELECT geopoly_group_bbox(_shape) FROM g WHERE 0
SELECT geopoly_json(geopoly_group_bbox(x)) FROM (SELECT 'bad' AS x UNION ALL SELECT '[[1,1],[2,1],[2,2],[1,1]]')
PRAGMA integrity_check
CREATE VIRTUAL TABLE h USING geopoly
INSERT INTO h VALUES('[[0,0],[1,0],[1,1],[0,0]]')
SELECT rowid, geopoly_json(_shape) FROM h
DROP TABLE h
SELECT name FROM sqlite_master
