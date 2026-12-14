//! Debugging aid: run the SQL of a file on a database with the port, with
//! FTS3 registered, printing rows as `a|b|c` (as the C `csql` does).
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let sql = std::fs::read(&a[2]).expect("sql file");
    let mut db = sqlite3::connection::Connection::open_default(&a[1]).expect("open");
    let _ = db.db_config(1004, 1);
    let _ = sqlite3::ext::fts3::init(&mut db);
    let mut cb = |vals: &[Option<Vec<u8>>], _names: &[Vec<u8>]| {
        let row: Vec<String> = vals
            .iter()
            .map(|v| {
                v.as_ref().map_or("NULL".to_string(), |b| {
                    String::from_utf8_lossy(b).into_owned()
                })
            })
            .collect();
        println!("{}", row.join("|"));
        true
    };
    if let Err((rc, msg)) = db.exec(&sql, Some(&mut cb)) {
        println!("ERROR {}: {}", rc.0, String::from_utf8_lossy(&msg));
    }
}
