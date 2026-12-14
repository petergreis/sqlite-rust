// swift-tools-version:5.7
//
// Swift interface of the Rust port of SQLite (crates/capi).
//
// The C library is built by Cargo, not by SwiftPM: run ./build-lib.sh first
// (it puts libsqlite3_capi.a in swift/lib), then
//
//     swift build -Xlinker -L"$PWD/lib"
//     swift test  -Xlinker -L"$PWD/lib"
import PackageDescription

let package = Package(
    name: "SQLitePort",
    platforms: [.macOS(.v12), .iOS(.v15)],
    products: [
        .library(name: "SQLitePort", targets: ["SQLitePort"]),
    ],
    targets: [
        // The C interface: crates/capi/include/sqlite3.h, linking
        // libsqlite3_capi.
        .systemLibrary(name: "CSQLitePort", path: "Sources/CSQLitePort"),
        .target(name: "SQLitePort", dependencies: ["CSQLitePort"]),
        .testTarget(name: "SQLitePortTests", dependencies: ["SQLitePort"]),
    ]
)
