import Foundation
import SQLitePort
import XCTest

final class SQLitePortTests: XCTestCase {
    func testVersion() {
        XCTAssertEqual(Database.version, "3.54.1")
    }

    func testTablesRowsAndTypes() throws {
        let db = try Database()
        try db.execute("CREATE TABLE t(a INTEGER PRIMARY KEY, b TEXT, c REAL, d BLOB)")
        try db.run("INSERT INTO t(b, c, d) VALUES(?, ?, ?)", "one", 1.5, Data([0, 255]))
        XCTAssertEqual(db.lastInsertRowID, 1)
        try db.run("INSERT INTO t(b, c, d) VALUES(?, ?, ?)", "two", nil as Double?, nil as Data?)
        XCTAssertEqual(db.changes, 1)
        XCTAssertEqual(db.totalChanges, 2)

        let rows = try db.query("SELECT a, b, c, d FROM t ORDER BY a")
        XCTAssertEqual(rows.count, 2)
        XCTAssertEqual(rows[0]["a"], .integer(1))
        XCTAssertEqual(rows[0]["b"]?.text, "one")
        XCTAssertEqual(rows[0][2], .real(1.5))
        XCTAssertEqual(rows[0]["d"]?.blob, Data([0, 255]))
        XCTAssertEqual(rows[1]["c"], .null)
        XCTAssertEqual(rows[1]["d"], .null)
        XCTAssertEqual(try db.scalar("SELECT count(*) FROM t WHERE b LIKE ?", "t%"), .integer(1))
        XCTAssertNil(try db.scalar("SELECT 1 WHERE 0"))
    }

    func testPreparedStatementReuse() throws {
        let db = try Database()
        try db.execute("CREATE TABLE kv(k TEXT PRIMARY KEY, v INTEGER)")
        let ins = try db.prepare("INSERT INTO kv VALUES(:k, :v)")
        XCTAssertEqual(ins.parameterCount, 2)
        XCTAssertFalse(ins.isReadOnly)
        try db.transaction {
            for i in 0..<100 {
                try ins.bind([":k": "key\(i)", ":v": i])
                try ins.run()
            }
        }
        XCTAssertEqual(try db.scalar("SELECT sum(v) FROM kv"), .integer(4950))
        let sel = try db.prepare("SELECT v FROM kv WHERE k = ?")
        XCTAssertEqual(sel.columnNames, ["v"])
        try sel.bind(["key42"])
        XCTAssertTrue(try sel.step())
        XCTAssertEqual(sel.value(at: 0), .integer(42))
        XCTAssertFalse(try sel.step())
    }

    func testErrors() throws {
        let db = try Database()
        XCTAssertThrowsError(try db.execute("SELECT * FROM nosuch")) { e in
            let e = e as! SQLiteError
            XCTAssertEqual(e.primaryCode, 1)
            XCTAssertEqual(e.message, "no such table: nosuch")
        }
        try db.execute("CREATE TABLE u(x UNIQUE)")
        try db.run("INSERT INTO u VALUES(1)")
        XCTAssertThrowsError(try db.run("INSERT INTO u VALUES(1)")) { e in
            XCTAssertEqual((e as! SQLiteError).code, 2067)  // SQLITE_CONSTRAINT_UNIQUE
        }
        XCTAssertThrowsError(try db.prepare("SELEC 1"))
        XCTAssertThrowsError(try Database(path: "/nonexistent/dir/x.db", flags: .readWrite))
    }

    func testTransactionRollsBackOnError() throws {
        let db = try Database()
        try db.execute("CREATE TABLE t(x)")
        struct Stop: Error {}
        XCTAssertThrowsError(try db.transaction {
            try db.run("INSERT INTO t VALUES(1)")
            throw Stop()
        })
        XCTAssertTrue(db.isAutocommit)
        XCTAssertEqual(try db.scalar("SELECT count(*) FROM t"), .integer(0))
    }

    func testFunctionsAndCollations() throws {
        let db = try Database()
        try db.createFunction("twice", argumentCount: 1, deterministic: true) { args in
            args[0].integer.map { $0 * 2 }
        }
        try db.createFunction("joined") { args in
            args.map { $0.description }.joined(separator: ",")
        }
        try db.createFunction("boom", argumentCount: 0) { _ in
            throw SQLiteError(code: 1, message: "boom says no")
        }
        XCTAssertEqual(try db.scalar("SELECT twice(21)"), .integer(42))
        XCTAssertEqual(try db.scalar("SELECT twice(NULL)"), .null)
        XCTAssertEqual(try db.scalar("SELECT joined(1, 'a', NULL, 2.5)"), .text("1,a,NULL,2.5"))
        XCTAssertThrowsError(try db.scalar("SELECT boom()")) { e in
            XCTAssertEqual((e as! SQLiteError).message, "boom says no")
        }

        try db.createAggregate("product", argumentCount: 1, initial: { 1.0 },
                               step: { state, args in state *= args[0].real ?? 1 },
                               final: { $0 })
        try db.execute("CREATE TABLE n(g, x); INSERT INTO n VALUES(1, 2), (1, 3), (2, 5), (2, 7)")
        let rows = try db.query("SELECT g, product(x) FROM n GROUP BY g ORDER BY g")
        XCTAssertEqual(rows.map { $0[1] }, [.real(6), .real(35)])
        XCTAssertEqual(try db.scalar("SELECT product(x) FROM n WHERE 0"), .real(1))

        try db.createCollation("reverse") { a, b in
            a == b ? .orderedSame : (a < b ? .orderedDescending : .orderedAscending)
        }
        try db.execute("CREATE TABLE w(s); INSERT INTO w VALUES('a'), ('c'), ('b')")
        let words = try db.query("SELECT s FROM w ORDER BY s COLLATE reverse").map { $0[0] }
        XCTAssertEqual(words, [.text("c"), .text("b"), .text("a")])
    }

    func testFileDatabaseAndBackup() throws {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("sqlite-port-swift-\(getpid())")
        try? FileManager.default.removeItem(at: dir)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }
        let path = dir.appendingPathComponent("a.db").path

        do {
            let db = try Database(path: path)
            try db.execute("CREATE TABLE t(x); INSERT INTO t VALUES(1), (2), (3)")
            XCTAssertEqual(db.filename()?.hasSuffix("a.db"), true)

            let copy = try Database()
            try db.backup(to: copy)
            XCTAssertEqual(try copy.scalar("SELECT sum(x) FROM t"), .integer(6))
        }
        let again = try Database(path: path, flags: .readOnly)
        XCTAssertEqual(try again.scalar("SELECT count(*) FROM t"), .integer(3))
        XCTAssertThrowsError(try again.execute("INSERT INTO t VALUES(4)"))
    }
}
