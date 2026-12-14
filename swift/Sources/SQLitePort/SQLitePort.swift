// A Swift interface to the Rust port of SQLite, over its C interface
// (crates/capi).
//
//     let db = try Database(path: "app.db")
//     try db.execute("CREATE TABLE t(a INTEGER PRIMARY KEY, b TEXT)")
//     try db.run("INSERT INTO t(b) VALUES(?)", "hello")
//     for row in try db.query("SELECT a, b FROM t") {
//         print(row["a"]?.integer ?? 0, row["b"]?.text ?? "")
//     }
//
// A `Database` and its statements are used by one thread at a time (the C
// library is multi-thread, not serialized); `interrupt()` may be called
// from any thread.

import CSQLitePort
import Foundation

/// `SQLITE_TRANSIENT`: SQLite copies the bytes before the call returns.
private let SQLITE_TRANSIENT = unsafeBitCast(-1, to: sqlite3_destructor_type.self)

// MARK: - Errors

/// An error from SQLite: its (extended) result code and message.
public struct SQLiteError: Error, CustomStringConvertible, Equatable {
    /// The extended result code (`SQLITE_CONSTRAINT_UNIQUE`, ...).
    public let code: Int32
    /// The message (`sqlite3_errmsg`).
    public let message: String

    public init(code: Int32, message: String) {
        self.code = code
        self.message = message
    }

    /// The primary result code (`SQLITE_CONSTRAINT`, ...).
    public var primaryCode: Int32 { code & 0xff }

    public var description: String { "SQLite error \(code): \(message)" }
}

// MARK: - Values

/// A value stored in or returned by SQLite.
public enum Value: Equatable, Hashable, CustomStringConvertible {
    case null
    case integer(Int64)
    case real(Double)
    case text(String)
    case blob(Data)

    /// The value as an integer, if it is one.
    public var integer: Int64? {
        if case .integer(let v) = self { return v }
        return nil
    }

    /// The value as a double: reals and integers.
    public var real: Double? {
        switch self {
        case .real(let v): return v
        case .integer(let v): return Double(v)
        default: return nil
        }
    }

    /// The value as text, if it is text.
    public var text: String? {
        if case .text(let v) = self { return v }
        return nil
    }

    /// The value as a blob, if it is one.
    public var blob: Data? {
        if case .blob(let v) = self { return v }
        return nil
    }

    /// Is it NULL?
    public var isNull: Bool { self == .null }

    public var description: String {
        switch self {
        case .null: return "NULL"
        case .integer(let v): return String(v)
        case .real(let v): return String(v)
        case .text(let v): return v
        case .blob(let v): return "x'" + v.map { String(format: "%02x", $0) }.joined() + "'"
        }
    }
}

/// Something that can be bound to a statement parameter.
public protocol SQLiteBindable {
    var sqliteValue: Value { get }
}

extension Value: SQLiteBindable { public var sqliteValue: Value { self } }
extension Int: SQLiteBindable { public var sqliteValue: Value { .integer(Int64(self)) } }
extension Int32: SQLiteBindable { public var sqliteValue: Value { .integer(Int64(self)) } }
extension Int64: SQLiteBindable { public var sqliteValue: Value { .integer(self) } }
extension Bool: SQLiteBindable { public var sqliteValue: Value { .integer(self ? 1 : 0) } }
extension Double: SQLiteBindable { public var sqliteValue: Value { .real(self) } }
extension String: SQLiteBindable { public var sqliteValue: Value { .text(self) } }
extension Data: SQLiteBindable { public var sqliteValue: Value { .blob(self) } }
extension Optional: SQLiteBindable where Wrapped: SQLiteBindable {
    public var sqliteValue: Value { self?.sqliteValue ?? .null }
}

// MARK: - Rows

/// One result row: its values by position or by column name.
public struct Row: CustomStringConvertible {
    /// The column names.
    public let columns: [String]
    /// The values, in column order.
    public let values: [Value]

    /// The value of column `index`.
    public subscript(index: Int) -> Value { values[index] }

    /// The value of the first column named `name`.
    public subscript(name: String) -> Value? {
        columns.firstIndex(of: name).map { values[$0] }
    }

    public var description: String {
        zip(columns, values).map { "\($0)=\($1)" }.joined(separator: " ")
    }
}

// MARK: - Database

/// A connection to a database (`sqlite3*`).
public final class Database {
    /// The C handle, for calls not wrapped here.
    public private(set) var handle: OpaquePointer?

    /// How to open a database.
    public struct OpenFlags: OptionSet {
        public let rawValue: Int32
        public init(rawValue: Int32) { self.rawValue = rawValue }

        public static let readOnly = OpenFlags(rawValue: SQLITE_OPEN_READONLY)
        public static let readWrite = OpenFlags(rawValue: SQLITE_OPEN_READWRITE)
        public static let create = OpenFlags(rawValue: SQLITE_OPEN_CREATE)
        public static let uri = OpenFlags(rawValue: SQLITE_OPEN_URI)
        public static let memory = OpenFlags(rawValue: SQLITE_OPEN_MEMORY)
        public static let noMutex = OpenFlags(rawValue: SQLITE_OPEN_NOMUTEX)
        /// Read-write, created if missing (the default).
        public static let `default`: OpenFlags = [.readWrite, .create]
    }

    /// Open (or create) the database at `path`; ":memory:" for a private
    /// in-memory database.
    public init(path: String = ":memory:", flags: OpenFlags = .default) throws {
        var db: OpaquePointer?
        let rc = sqlite3_open_v2(path, &db, flags.rawValue, nil)
        if rc != SQLITE_OK {
            let message = db.map { String(cString: sqlite3_errmsg($0)) } ?? "out of memory"
            sqlite3_close(db)
            throw SQLiteError(code: rc, message: message)
        }
        sqlite3_extended_result_codes(db, 1)
        handle = db
    }

    deinit {
        sqlite3_close_v2(handle)
    }

    /// Close the connection now (statements still alive close it when
    /// they go).
    public func close() {
        sqlite3_close_v2(handle)
        handle = nil
    }

    /// The error of the last call, as a Swift error.
    func error(_ rc: Int32) -> SQLiteError {
        let message = handle.flatMap { sqlite3_errmsg($0) }.map { String(cString: $0) }
            ?? String(cString: sqlite3_errstr(rc))
        return SQLiteError(code: rc, message: message)
    }

    /// Throw for a result code other than `SQLITE_OK`.
    func check(_ rc: Int32) throws {
        if rc != SQLITE_OK { throw error(rc) }
    }

    /// Run one or more statements, ignoring their rows.
    public func execute(_ sql: String) throws {
        var errmsg: UnsafeMutablePointer<CChar>?
        let rc = sqlite3_exec(handle, sql, nil, nil, &errmsg)
        defer { sqlite3_free(errmsg) }
        if rc != SQLITE_OK {
            let message = errmsg.map { String(cString: $0) } ?? String(cString: sqlite3_errstr(rc))
            throw SQLiteError(code: sqlite3_extended_errcode(handle), message: message)
        }
    }

    /// Compile one statement.
    public func prepare(_ sql: String) throws -> Statement {
        try Statement(database: self, sql: sql)
    }

    /// Run one statement with `parameters`, ignoring its rows.
    public func run(_ sql: String, _ parameters: SQLiteBindable...) throws {
        let st = try prepare(sql)
        try st.bind(parameters)
        try st.run()
    }

    /// All the rows of one statement run with `parameters`.
    public func query(_ sql: String, _ parameters: SQLiteBindable...) throws -> [Row] {
        let st = try prepare(sql)
        try st.bind(parameters)
        return try st.all()
    }

    /// The first column of the first row of `sql`, if it has a row.
    public func scalar(_ sql: String, _ parameters: SQLiteBindable...) throws -> Value? {
        let st = try prepare(sql)
        try st.bind(parameters)
        return try st.step() ? st.value(at: 0) : nil
    }

    /// Run `body` in a transaction: committed if it returns, rolled back
    /// if it throws.
    @discardableResult
    public func transaction<T>(_ body: () throws -> T) throws -> T {
        try execute("BEGIN")
        do {
            let r = try body()
            try execute("COMMIT")
            return r
        } catch {
            try? execute("ROLLBACK")
            throw error
        }
    }

    /// The row id of the last insert (`sqlite3_last_insert_rowid`).
    public var lastInsertRowID: Int64 { sqlite3_last_insert_rowid(handle) }

    /// Rows changed by the last statement (`sqlite3_changes64`).
    public var changes: Int64 { sqlite3_changes64(handle) }

    /// Rows changed since the connection opened.
    public var totalChanges: Int64 { sqlite3_total_changes64(handle) }

    /// Is the connection outside an explicit transaction?
    public var isAutocommit: Bool { sqlite3_get_autocommit(handle) != 0 }

    /// Wait up to `ms` milliseconds for locks held by others.
    public func setBusyTimeout(_ ms: Int32) {
        sqlite3_busy_timeout(handle, ms)
    }

    /// Stop the running statement (may be called from any thread).
    public func interrupt() {
        sqlite3_interrupt(handle)
    }

    /// The file of database `name` ("main", "temp", or an attached one).
    public func filename(_ name: String = "main") -> String? {
        sqlite3_db_filename(handle, name).map { String(cString: $0) }
    }

    /// The version of the library, "3.54.1".
    public static var version: String { String(cString: sqlite3_libversion()) }

    // MARK: Functions

    /// Define a scalar SQL function: `body` gets the arguments and returns
    /// the result (throwing makes the SQL fail with the error's text).
    /// `argumentCount` -1 takes any number.
    public func createFunction(
        _ name: String,
        argumentCount: Int32 = -1,
        deterministic: Bool = false,
        _ body: @escaping ([Value]) throws -> SQLiteBindable?
    ) throws {
        let box = Unmanaged.passRetained(FunctionBox(body)).toOpaque()
        var flags = SQLITE_UTF8
        if deterministic { flags |= SQLITE_DETERMINISTIC }
        let rc = sqlite3_create_function_v2(
            handle, name, argumentCount, flags, box,
            { ctx, argc, argv in
                let f = Unmanaged<FunctionBox>.fromOpaque(sqlite3_user_data(ctx)!)
                    .takeUnretainedValue()
                var args: [Value] = []
                for i in 0..<Int(argc) {
                    args.append(Value(sqliteValue: argv![i]))
                }
                do {
                    setResult(ctx, (try f.body(args))?.sqliteValue ?? .null)
                } catch let e as SQLiteError {
                    sqlite3_result_error(ctx, e.message, -1)
                } catch {
                    sqlite3_result_error(ctx, "\(error)", -1)
                }
            },
            nil, nil,
            { p in Unmanaged<FunctionBox>.fromOpaque(p!).release() })
        try check(rc)
    }

    /// Define an aggregate SQL function: `make` gives a fresh state for
    /// each group, `step` adds a row's arguments to it, `final` gives the
    /// result.
    public func createAggregate<State>(
        _ name: String,
        argumentCount: Int32 = -1,
        initial make: @escaping () -> State,
        step: @escaping (inout State, [Value]) throws -> Void,
        final: @escaping (State) throws -> SQLiteBindable?
    ) throws {
        let agg = AggregateBox<State>(make: make, step: step, final: final)
        let box = Unmanaged.passRetained(agg as AnyAggregateBox).toOpaque()
        let rc = sqlite3_create_function_v2(
            handle, name, argumentCount, SQLITE_UTF8, box, nil,
            aggregateStep, aggregateFinal, aggregateDestroy)
        try check(rc)
    }

    /// Define a collation: `compare` orders two strings.
    public func createCollation(
        _ name: String,
        _ compare: @escaping (String, String) -> ComparisonResult
    ) throws {
        let box = Unmanaged.passRetained(CollationBox(compare)).toOpaque()
        let rc = sqlite3_create_collation_v2(
            handle, name, SQLITE_UTF8, box,
            { p, n1, z1, n2, z2 in
                let c = Unmanaged<CollationBox>.fromOpaque(p!).takeUnretainedValue()
                let a = String(decoding: UnsafeRawBufferPointer(start: z1, count: Int(n1)),
                               as: UTF8.self)
                let b = String(decoding: UnsafeRawBufferPointer(start: z2, count: Int(n2)),
                               as: UTF8.self)
                switch c.compare(a, b) {
                case .orderedAscending: return -1
                case .orderedSame: return 0
                case .orderedDescending: return 1
                }
            },
            { p in Unmanaged<CollationBox>.fromOpaque(p!).release() })
        try check(rc)
    }

    /// Copy database `name` of this connection into database `destName`
    /// of `destination` (an online backup).
    public func backup(to destination: Database, name: String = "main",
                       destName: String = "main") throws {
        guard let b = sqlite3_backup_init(destination.handle, destName, handle, name) else {
            throw destination.error(sqlite3_errcode(destination.handle))
        }
        let rc = sqlite3_backup_step(b, -1)
        let rc2 = sqlite3_backup_finish(b)
        if rc != SQLITE_DONE { throw destination.error(rc) }
        try destination.check(rc2)
    }
}

// MARK: - Statement

/// A prepared statement (`sqlite3_stmt*`).
public final class Statement {
    /// The C handle, for calls not wrapped here.
    public private(set) var handle: OpaquePointer?
    /// The connection (kept alive while the statement is).
    public let database: Database

    init(database: Database, sql: String) throws {
        self.database = database
        var st: OpaquePointer?
        let rc = sqlite3_prepare_v2(database.handle, sql, -1, &st, nil)
        if rc != SQLITE_OK { throw database.error(rc) }
        guard let st else {
            throw SQLiteError(code: SQLITE_MISUSE, message: "no statement in: \(sql)")
        }
        handle = st
    }

    deinit {
        sqlite3_finalize(handle)
    }

    /// The SQL text.
    public var sql: String { sqlite3_sql(handle).map { String(cString: $0) } ?? "" }

    /// The number of result columns.
    public var columnCount: Int32 { sqlite3_column_count(handle) }

    /// The result column names.
    public var columnNames: [String] {
        (0..<columnCount).map { String(cString: sqlite3_column_name(handle, $0)) }
    }

    /// The number of parameters.
    public var parameterCount: Int32 { sqlite3_bind_parameter_count(handle) }

    /// The index of the parameter named `name` (":x", "@x", "$x"), or 0.
    public func parameterIndex(_ name: String) -> Int32 {
        sqlite3_bind_parameter_index(handle, name)
    }

    /// Does the statement leave the database as it was?
    public var isReadOnly: Bool { sqlite3_stmt_readonly(handle) != 0 }

    /// Bind `value` to parameter `index` (from 1).
    public func bind(_ value: SQLiteBindable?, at index: Int32) throws {
        let rc: Int32
        switch value?.sqliteValue ?? .null {
        case .null:
            rc = sqlite3_bind_null(handle, index)
        case .integer(let v):
            rc = sqlite3_bind_int64(handle, index, v)
        case .real(let v):
            rc = sqlite3_bind_double(handle, index, v)
        case .text(let v):
            rc = sqlite3_bind_text(handle, index, v, -1, SQLITE_TRANSIENT)
        case .blob(let v):
            rc = v.withUnsafeBytes { p in
                if v.isEmpty { return sqlite3_bind_zeroblob(handle, index, 0) }
                return sqlite3_bind_blob(handle, index, p.baseAddress, Int32(v.count),
                                         SQLITE_TRANSIENT)
            }
        }
        try database.check(rc)
    }

    /// Bind `values` to parameters 1, 2, ...
    public func bind(_ values: [SQLiteBindable]) throws {
        for (i, v) in values.enumerated() {
            try bind(v, at: Int32(i + 1))
        }
    }

    /// Bind values to named parameters (":x" -> value).
    public func bind(_ named: [String: SQLiteBindable]) throws {
        for (name, v) in named {
            let i = parameterIndex(name)
            if i == 0 {
                throw SQLiteError(code: SQLITE_RANGE, message: "no parameter named \(name)")
            }
            try bind(v, at: i)
        }
    }

    /// Clear the bindings (all NULL).
    public func clearBindings() {
        sqlite3_clear_bindings(handle)
    }

    /// Back to the start, keeping the bindings.
    public func reset() {
        sqlite3_reset(handle)
    }

    /// Run to the next row: true if there is one, false at the end.
    @discardableResult
    public func step() throws -> Bool {
        let rc = sqlite3_step(handle)
        switch rc {
        case SQLITE_ROW: return true
        case SQLITE_DONE: return false
        default:
            let e = database.error(sqlite3_reset(handle))
            throw e.code == SQLITE_OK ? database.error(rc) : e
        }
    }

    /// Run to the end, ignoring rows; then reset.
    public func run() throws {
        defer { sqlite3_reset(handle) }
        while try step() {}
    }

    /// The value of column `index` of the current row.
    public func value(at index: Int32) -> Value {
        switch sqlite3_column_type(handle, index) {
        case SQLITE_INTEGER:
            return .integer(sqlite3_column_int64(handle, index))
        case SQLITE_FLOAT:
            return .real(sqlite3_column_double(handle, index))
        case SQLITE_TEXT:
            guard let p = sqlite3_column_text(handle, index) else { return .text("") }
            let n = Int(sqlite3_column_bytes(handle, index))
            return .text(String(decoding: UnsafeBufferPointer(start: p, count: n),
                                as: UTF8.self))
        case SQLITE_BLOB:
            let n = Int(sqlite3_column_bytes(handle, index))
            guard let p = sqlite3_column_blob(handle, index), n > 0 else { return .blob(Data()) }
            return .blob(Data(bytes: p, count: n))
        default:
            return .null
        }
    }

    /// The current row.
    public var row: Row {
        Row(columns: columnNames, values: (0..<columnCount).map { value(at: $0) })
    }

    /// All the rows, from the start; then reset.
    public func all() throws -> [Row] {
        sqlite3_reset(handle)
        defer { sqlite3_reset(handle) }
        let names = columnNames
        var rows: [Row] = []
        while try step() {
            rows.append(Row(columns: names, values: (0..<columnCount).map { value(at: $0) }))
        }
        return rows
    }
}

// MARK: - Function plumbing

private final class FunctionBox {
    let body: ([Value]) throws -> SQLiteBindable?
    init(_ body: @escaping ([Value]) throws -> SQLiteBindable?) { self.body = body }
}

private final class CollationBox {
    let compare: (String, String) -> ComparisonResult
    init(_ compare: @escaping (String, String) -> ComparisonResult) { self.compare = compare }
}

/// An aggregate's callbacks, without its state type.
private class AnyAggregateBox {
    func step(_ ctx: OpaquePointer?, _ args: [Value]) {}
    func final(_ ctx: OpaquePointer?) {}
}

/// The states of the groups being aggregated are kept by the box, keyed by
/// a number stored in each group's `sqlite3_aggregate_context`.
private final class AggregateBox<State>: AnyAggregateBox {
    let make: () -> State
    let stepBody: (inout State, [Value]) throws -> Void
    let finalBody: (State) throws -> SQLiteBindable?
    var states: [Int: State] = [:]
    var nextKey = 1

    init(make: @escaping () -> State,
         step: @escaping (inout State, [Value]) throws -> Void,
         final: @escaping (State) throws -> SQLiteBindable?) {
        self.make = make
        self.stepBody = step
        self.finalBody = final
    }

    override func step(_ ctx: OpaquePointer?, _ args: [Value]) {
        guard let p = sqlite3_aggregate_context(ctx, Int32(MemoryLayout<Int>.size)) else {
            sqlite3_result_error_nomem(ctx)
            return
        }
        let slot = p.assumingMemoryBound(to: Int.self)
        if slot.pointee == 0 {
            slot.pointee = nextKey
            nextKey += 1
        }
        var state = states[slot.pointee] ?? make()
        do {
            try stepBody(&state, args)
            states[slot.pointee] = state
        } catch {
            states[slot.pointee] = nil
            sqlite3_result_error(ctx, "\(error)", -1)
        }
    }

    override func final(_ ctx: OpaquePointer?) {
        var key = 0
        if let p = sqlite3_aggregate_context(ctx, 0) {
            key = p.assumingMemoryBound(to: Int.self).pointee
        }
        let state = states.removeValue(forKey: key) ?? make()
        do {
            setResult(ctx, (try finalBody(state))?.sqliteValue ?? .null)
        } catch {
            sqlite3_result_error(ctx, "\(error)", -1)
        }
    }
}

// The C callbacks of aggregates, outside the generic function (a C
// function pointer cannot be formed in a generic context).
private let aggregateStep:
    @convention(c) (OpaquePointer?, Int32, UnsafeMutablePointer<OpaquePointer?>?) -> Void = {
        ctx, argc, argv in
        let a = Unmanaged<AnyAggregateBox>.fromOpaque(sqlite3_user_data(ctx)!)
            .takeUnretainedValue()
        var args: [Value] = []
        for i in 0..<Int(argc) {
            args.append(Value(sqliteValue: argv![i]))
        }
        a.step(ctx, args)
    }

private let aggregateFinal: @convention(c) (OpaquePointer?) -> Void = { ctx in
    let a = Unmanaged<AnyAggregateBox>.fromOpaque(sqlite3_user_data(ctx)!)
        .takeUnretainedValue()
    a.final(ctx)
}

private let aggregateDestroy: @convention(c) (UnsafeMutableRawPointer?) -> Void = { p in
    Unmanaged<AnyAggregateBox>.fromOpaque(p!).release()
}

/// Set a function's result.
private func setResult(_ ctx: OpaquePointer?, _ v: Value) {
    switch v {
    case .null:
        sqlite3_result_null(ctx)
    case .integer(let i):
        sqlite3_result_int64(ctx, i)
    case .real(let d):
        sqlite3_result_double(ctx, d)
    case .text(let s):
        sqlite3_result_text(ctx, s, -1, SQLITE_TRANSIENT)
    case .blob(let d):
        if d.isEmpty {
            sqlite3_result_zeroblob(ctx, 0)
        } else {
            d.withUnsafeBytes { p in
                sqlite3_result_blob(ctx, p.baseAddress, Int32(d.count), SQLITE_TRANSIENT)
            }
        }
    }
}

extension Value {
    /// A function argument as a `Value`.
    init(sqliteValue v: OpaquePointer?) {
        switch sqlite3_value_type(v) {
        case SQLITE_INTEGER:
            self = .integer(sqlite3_value_int64(v))
        case SQLITE_FLOAT:
            self = .real(sqlite3_value_double(v))
        case SQLITE_TEXT:
            if let p = sqlite3_value_text(v) {
                let n = Int(sqlite3_value_bytes(v))
                self = .text(String(decoding: UnsafeBufferPointer(start: p, count: n),
                                    as: UTF8.self))
            } else {
                self = .text("")
            }
        case SQLITE_BLOB:
            let n = Int(sqlite3_value_bytes(v))
            if let p = sqlite3_value_blob(v), n > 0 {
                self = .blob(Data(bytes: p, count: n))
            } else {
                self = .blob(Data())
            }
        default:
            self = .null
        }
    }
}
