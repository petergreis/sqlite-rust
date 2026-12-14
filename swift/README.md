# SQLitePort: Swift interface to the Rust port of SQLite

A Swift package over the port's C interface (`crates/capi`): an idiomatic
layer (`Database`, `Statement`, `Value`, `Row`, throwing `SQLiteError`)
plus the raw C API as the `CSQLitePort` module for anything not wrapped.

## Building

The C library is built by Cargo, then linked by SwiftPM:

```
./build-lib.sh                       # cargo build, copies libsqlite3_capi.a into swift/lib
swift build -Xlinker -L"$PWD/lib"
swift test  -Xlinker -L"$PWD/lib"
```

(macOS 12+; CI runs the tests on macOS.)  To use it from another package,
add this one as a path or git dependency and pass the same `-Xlinker -L`
flag, or put `libsqlite3_capi.a` where your linker finds it.  For iOS,
build the library for the iOS targets
(`cargo build --release -p sqlite3-capi --target aarch64-apple-ios`) and
link that one.

## Using it

```swift
import SQLitePort

let db = try Database(path: "app.db")          // or Database() for :memory:
try db.execute("CREATE TABLE IF NOT EXISTS t(a INTEGER PRIMARY KEY, b TEXT)")
try db.run("INSERT INTO t(b) VALUES(?)", "hello")
print(db.lastInsertRowID)

for row in try db.query("SELECT a, b FROM t WHERE a > ?", 0) {
    print(row["a"]?.integer ?? 0, row["b"]?.text ?? "")
}

// Prepared statements, named parameters, transactions
let ins = try db.prepare("INSERT INTO t(b) VALUES(:b)")
try db.transaction {
    for word in ["one", "two", "three"] {
        try ins.bind([":b": word])
        try ins.run()
    }
}

// Functions, aggregates and collations in Swift
try db.createFunction("twice", argumentCount: 1, deterministic: true) { args in
    args[0].integer.map { $0 * 2 }
}
try db.createAggregate("product", argumentCount: 1, initial: { 1.0 },
                       step: { state, args in state *= args[0].real ?? 1 },
                       final: { $0 })
try db.createCollation("nocase_reverse") { a, b in
    b.lowercased().compare(a.lowercased())
}

// Errors carry SQLite's extended code and message
do {
    try db.execute("SELECT * FROM nosuch")
} catch let e as SQLiteError {
    print(e.code, e.message)                    // 1 no such table: nosuch
}

// Online backup
let copy = try Database()
try db.backup(to: copy)
```

`Value` is `.null`, `.integer(Int64)`, `.real(Double)`, `.text(String)` or
`.blob(Data)`; `Int`, `Int64`, `Int32`, `Bool`, `Double`, `String`, `Data`,
their optionals and `Value` itself can be bound.  `db.handle` and
`statement.handle` are the C pointers, for calling `CSQLitePort`
functions directly.

A `Database` and its statements are used by one thread at a time;
`interrupt()` may be called from any thread.  Swift functions and
collations must not use their own `Database` while they run.
