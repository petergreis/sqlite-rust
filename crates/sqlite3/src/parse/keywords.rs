//! SQL keywords.
//!
//! Port of the `keywordhash.h` file that `tool/mkkeywordhash.c` generates,
//! plus `sqlite3_keyword_count`, `sqlite3_keyword_name` and
//! `sqlite3_keyword_check`.  C uses a generated perfect hash to keep the
//! table small.  Here a `match` on the upper-cased word does the lookup.
//!
//! [`KEYWORDS`] lists the keywords in the order C returns them from
//! `sqlite3_keyword_name()`.  It was generated from SQLite 3.54.1 with the
//! default compile-time options by `tools/codegen/run.sh`.

use super::token::Tk;

/// Every keyword and the token it produces, in `sqlite3_keyword_name()`
/// order.
pub static KEYWORDS: [(&str, Tk); 147] = [
    ("REINDEX", Tk::Reindex),
    ("INDEXED", Tk::Indexed),
    ("INDEX", Tk::Index),
    ("DESC", Tk::Desc),
    ("ESCAPE", Tk::Escape),
    ("EACH", Tk::Each),
    ("CHECK", Tk::Check),
    ("KEY", Tk::Key),
    ("BEFORE", Tk::Before),
    ("FOREIGN", Tk::Foreign),
    ("FOR", Tk::For),
    ("IGNORE", Tk::Ignore),
    ("REGEXP", Tk::LikeKw),
    ("EXPLAIN", Tk::Explain),
    ("INSTEAD", Tk::Instead),
    ("ADD", Tk::Add),
    ("DATABASE", Tk::Database),
    ("AS", Tk::As),
    ("SELECT", Tk::Select),
    ("TABLE", Tk::Table),
    ("LEFT", Tk::JoinKw),
    ("THEN", Tk::Then),
    ("END", Tk::End),
    ("DEFERRABLE", Tk::Deferrable),
    ("ELSE", Tk::Else),
    ("EXCLUDE", Tk::Exclude),
    ("DELETE", Tk::Delete),
    ("TEMPORARY", Tk::Temp),
    ("TEMP", Tk::Temp),
    ("OR", Tk::Or),
    ("ISNULL", Tk::Isnull),
    ("NULLS", Tk::Nulls),
    ("SAVEPOINT", Tk::Savepoint),
    ("INTERSECT", Tk::Intersect),
    ("TIES", Tk::Ties),
    ("NOTNULL", Tk::Notnull),
    ("NOT", Tk::Not),
    ("NO", Tk::No),
    ("NULL", Tk::Null),
    ("LIKE", Tk::LikeKw),
    ("EXCEPT", Tk::Except),
    ("TRANSACTION", Tk::Transaction),
    ("ACTION", Tk::Action),
    ("ON", Tk::On),
    ("NATURAL", Tk::JoinKw),
    ("ALTER", Tk::Alter),
    ("RAISE", Tk::Raise),
    ("EXCLUSIVE", Tk::Exclusive),
    ("EXISTS", Tk::Exists),
    ("CONSTRAINT", Tk::Constraint),
    ("INTO", Tk::Into),
    ("OFFSET", Tk::Offset),
    ("OF", Tk::Of),
    ("SET", Tk::Set),
    ("TRIGGER", Tk::Trigger),
    ("RANGE", Tk::Range),
    ("GENERATED", Tk::Generated),
    ("DETACH", Tk::Detach),
    ("HAVING", Tk::Having),
    ("GLOB", Tk::LikeKw),
    ("BEGIN", Tk::Begin),
    ("INNER", Tk::JoinKw),
    ("REFERENCES", Tk::References),
    ("UNIQUE", Tk::Unique),
    ("QUERY", Tk::Query),
    ("WITHOUT", Tk::Without),
    ("WITH", Tk::With),
    ("OUTER", Tk::JoinKw),
    ("RELEASE", Tk::Release),
    ("ATTACH", Tk::Attach),
    ("BETWEEN", Tk::Between),
    ("NOTHING", Tk::Nothing),
    ("GROUPS", Tk::Groups),
    ("GROUP", Tk::Group),
    ("CASCADE", Tk::Cascade),
    ("ASC", Tk::Asc),
    ("DEFAULT", Tk::Default),
    ("CASE", Tk::Case),
    ("COLLATE", Tk::Collate),
    ("CREATE", Tk::Create),
    ("CURRENT_DATE", Tk::CtimeKw),
    ("IMMEDIATE", Tk::Immediate),
    ("JOIN", Tk::Join),
    ("INSERT", Tk::Insert),
    ("MATCH", Tk::Match),
    ("PLAN", Tk::Plan),
    ("ANALYZE", Tk::Analyze),
    ("PRAGMA", Tk::Pragma),
    ("MATERIALIZED", Tk::Materialized),
    ("DEFERRED", Tk::Deferred),
    ("DISTINCT", Tk::Distinct),
    ("IS", Tk::Is),
    ("UPDATE", Tk::Update),
    ("VALUES", Tk::Values),
    ("VIRTUAL", Tk::Virtual),
    ("ALWAYS", Tk::Always),
    ("WHEN", Tk::When),
    ("WHERE", Tk::Where),
    ("RECURSIVE", Tk::Recursive),
    ("ABORT", Tk::Abort),
    ("AFTER", Tk::After),
    ("RENAME", Tk::Rename),
    ("AND", Tk::And),
    ("DROP", Tk::Drop),
    ("PARTITION", Tk::Partition),
    ("AUTOINCREMENT", Tk::Autoincr),
    ("TO", Tk::To),
    ("IN", Tk::In),
    ("CAST", Tk::Cast),
    ("COLUMN", Tk::Columnkw),
    ("COMMIT", Tk::Commit),
    ("CONFLICT", Tk::Conflict),
    ("CROSS", Tk::JoinKw),
    ("CURRENT_TIMESTAMP", Tk::CtimeKw),
    ("CURRENT_TIME", Tk::CtimeKw),
    ("CURRENT", Tk::Current),
    ("PRECEDING", Tk::Preceding),
    ("FAIL", Tk::Fail),
    ("LAST", Tk::Last),
    ("FILTER", Tk::Filter),
    ("REPLACE", Tk::Replace),
    ("FIRST", Tk::First),
    ("FOLLOWING", Tk::Following),
    ("FROM", Tk::From),
    ("FULL", Tk::JoinKw),
    ("LIMIT", Tk::Limit),
    ("IF", Tk::If),
    ("ORDER", Tk::Order),
    ("RESTRICT", Tk::Restrict),
    ("OTHERS", Tk::Others),
    ("OVER", Tk::Over),
    ("RETURNING", Tk::Returning),
    ("RIGHT", Tk::JoinKw),
    ("ROLLBACK", Tk::Rollback),
    ("ROWS", Tk::Rows),
    ("ROW", Tk::Row),
    ("UNBOUNDED", Tk::Unbounded),
    ("UNION", Tk::Union),
    ("USING", Tk::Using),
    ("VACUUM", Tk::Vacuum),
    ("VIEW", Tk::View),
    ("WINDOW", Tk::Window),
    ("DO", Tk::Do),
    ("BY", Tk::By),
    ("INITIALLY", Tk::Initially),
    ("ALL", Tk::All),
    ("PRIMARY", Tk::Primary),
];

/// The longest keyword.
const MAX_KEYWORD_LEN: usize = 17;

/// `sqlite3KeywordCode`: the token for the identifier `z` if it is a
/// keyword, or [`Tk::Id`].
///
/// Letters compare without regard to case.  As in C, the comparison clears
/// bit 0x20 of each input byte, so only ASCII letters fold.
pub fn keyword_code(z: &[u8]) -> Tk {
    let n = z.len();
    if !(2..=MAX_KEYWORD_LEN).contains(&n) {
        return Tk::Id;
    }
    let mut buf = [0u8; MAX_KEYWORD_LEN];
    for (d, &s) in buf.iter_mut().zip(z) {
        *d = s & !0x20;
    }
    match &buf[..n] {
        b"REINDEX" => Tk::Reindex,
        b"INDEXED" => Tk::Indexed,
        b"INDEX" => Tk::Index,
        b"DESC" => Tk::Desc,
        b"ESCAPE" => Tk::Escape,
        b"EACH" => Tk::Each,
        b"CHECK" => Tk::Check,
        b"KEY" => Tk::Key,
        b"BEFORE" => Tk::Before,
        b"FOREIGN" => Tk::Foreign,
        b"FOR" => Tk::For,
        b"IGNORE" => Tk::Ignore,
        b"REGEXP" => Tk::LikeKw,
        b"EXPLAIN" => Tk::Explain,
        b"INSTEAD" => Tk::Instead,
        b"ADD" => Tk::Add,
        b"DATABASE" => Tk::Database,
        b"AS" => Tk::As,
        b"SELECT" => Tk::Select,
        b"TABLE" => Tk::Table,
        b"LEFT" => Tk::JoinKw,
        b"THEN" => Tk::Then,
        b"END" => Tk::End,
        b"DEFERRABLE" => Tk::Deferrable,
        b"ELSE" => Tk::Else,
        b"EXCLUDE" => Tk::Exclude,
        b"DELETE" => Tk::Delete,
        b"TEMPORARY" => Tk::Temp,
        b"TEMP" => Tk::Temp,
        b"OR" => Tk::Or,
        b"ISNULL" => Tk::Isnull,
        b"NULLS" => Tk::Nulls,
        b"SAVEPOINT" => Tk::Savepoint,
        b"INTERSECT" => Tk::Intersect,
        b"TIES" => Tk::Ties,
        b"NOTNULL" => Tk::Notnull,
        b"NOT" => Tk::Not,
        b"NO" => Tk::No,
        b"NULL" => Tk::Null,
        b"LIKE" => Tk::LikeKw,
        b"EXCEPT" => Tk::Except,
        b"TRANSACTION" => Tk::Transaction,
        b"ACTION" => Tk::Action,
        b"ON" => Tk::On,
        b"NATURAL" => Tk::JoinKw,
        b"ALTER" => Tk::Alter,
        b"RAISE" => Tk::Raise,
        b"EXCLUSIVE" => Tk::Exclusive,
        b"EXISTS" => Tk::Exists,
        b"CONSTRAINT" => Tk::Constraint,
        b"INTO" => Tk::Into,
        b"OFFSET" => Tk::Offset,
        b"OF" => Tk::Of,
        b"SET" => Tk::Set,
        b"TRIGGER" => Tk::Trigger,
        b"RANGE" => Tk::Range,
        b"GENERATED" => Tk::Generated,
        b"DETACH" => Tk::Detach,
        b"HAVING" => Tk::Having,
        b"GLOB" => Tk::LikeKw,
        b"BEGIN" => Tk::Begin,
        b"INNER" => Tk::JoinKw,
        b"REFERENCES" => Tk::References,
        b"UNIQUE" => Tk::Unique,
        b"QUERY" => Tk::Query,
        b"WITHOUT" => Tk::Without,
        b"WITH" => Tk::With,
        b"OUTER" => Tk::JoinKw,
        b"RELEASE" => Tk::Release,
        b"ATTACH" => Tk::Attach,
        b"BETWEEN" => Tk::Between,
        b"NOTHING" => Tk::Nothing,
        b"GROUPS" => Tk::Groups,
        b"GROUP" => Tk::Group,
        b"CASCADE" => Tk::Cascade,
        b"ASC" => Tk::Asc,
        b"DEFAULT" => Tk::Default,
        b"CASE" => Tk::Case,
        b"COLLATE" => Tk::Collate,
        b"CREATE" => Tk::Create,
        b"CURRENT_DATE" => Tk::CtimeKw,
        b"IMMEDIATE" => Tk::Immediate,
        b"JOIN" => Tk::Join,
        b"INSERT" => Tk::Insert,
        b"MATCH" => Tk::Match,
        b"PLAN" => Tk::Plan,
        b"ANALYZE" => Tk::Analyze,
        b"PRAGMA" => Tk::Pragma,
        b"MATERIALIZED" => Tk::Materialized,
        b"DEFERRED" => Tk::Deferred,
        b"DISTINCT" => Tk::Distinct,
        b"IS" => Tk::Is,
        b"UPDATE" => Tk::Update,
        b"VALUES" => Tk::Values,
        b"VIRTUAL" => Tk::Virtual,
        b"ALWAYS" => Tk::Always,
        b"WHEN" => Tk::When,
        b"WHERE" => Tk::Where,
        b"RECURSIVE" => Tk::Recursive,
        b"ABORT" => Tk::Abort,
        b"AFTER" => Tk::After,
        b"RENAME" => Tk::Rename,
        b"AND" => Tk::And,
        b"DROP" => Tk::Drop,
        b"PARTITION" => Tk::Partition,
        b"AUTOINCREMENT" => Tk::Autoincr,
        b"TO" => Tk::To,
        b"IN" => Tk::In,
        b"CAST" => Tk::Cast,
        b"COLUMN" => Tk::Columnkw,
        b"COMMIT" => Tk::Commit,
        b"CONFLICT" => Tk::Conflict,
        b"CROSS" => Tk::JoinKw,
        b"CURRENT_TIMESTAMP" => Tk::CtimeKw,
        b"CURRENT_TIME" => Tk::CtimeKw,
        b"CURRENT" => Tk::Current,
        b"PRECEDING" => Tk::Preceding,
        b"FAIL" => Tk::Fail,
        b"LAST" => Tk::Last,
        b"FILTER" => Tk::Filter,
        b"REPLACE" => Tk::Replace,
        b"FIRST" => Tk::First,
        b"FOLLOWING" => Tk::Following,
        b"FROM" => Tk::From,
        b"FULL" => Tk::JoinKw,
        b"LIMIT" => Tk::Limit,
        b"IF" => Tk::If,
        b"ORDER" => Tk::Order,
        b"RESTRICT" => Tk::Restrict,
        b"OTHERS" => Tk::Others,
        b"OVER" => Tk::Over,
        b"RETURNING" => Tk::Returning,
        b"RIGHT" => Tk::JoinKw,
        b"ROLLBACK" => Tk::Rollback,
        b"ROWS" => Tk::Rows,
        b"ROW" => Tk::Row,
        b"UNBOUNDED" => Tk::Unbounded,
        b"UNION" => Tk::Union,
        b"USING" => Tk::Using,
        b"VACUUM" => Tk::Vacuum,
        b"VIEW" => Tk::View,
        b"WINDOW" => Tk::Window,
        b"DO" => Tk::Do,
        b"BY" => Tk::By,
        b"INITIALLY" => Tk::Initially,
        b"ALL" => Tk::All,
        b"PRIMARY" => Tk::Primary,
        _ => Tk::Id,
    }
}

/// `sqlite3_keyword_count`
pub fn keyword_count() -> usize {
    KEYWORDS.len()
}

/// `sqlite3_keyword_name`: the `i`-th keyword, or `None` if out of range.
pub fn keyword_name(i: usize) -> Option<&'static str> {
    KEYWORDS.get(i).map(|(k, _)| *k)
}

/// `sqlite3_keyword_check`: is `z` a keyword?
pub fn keyword_check(z: &[u8]) -> bool {
    keyword_code(z) != Tk::Id
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_and_lookup_agree() {
        for (k, t) in KEYWORDS.iter() {
            assert_eq!(keyword_code(k.as_bytes()), *t, "{k}");
            assert_eq!(keyword_code(k.to_ascii_lowercase().as_bytes()), *t, "{k}");
        }
        assert_eq!(keyword_code(b"selec"), Tk::Id);
        assert_eq!(keyword_code(b"selectx"), Tk::Id);
        assert_eq!(keyword_code(b"x"), Tk::Id);
        assert!(keyword_check(b"Select"));
        assert!(!keyword_check(b"foo"));
        assert_eq!(keyword_count(), KEYWORDS.len());
        assert_eq!(keyword_name(0), Some(KEYWORDS[0].0));
        assert_eq!(keyword_name(KEYWORDS.len()), None);
    }
}
