//! Token codes.
//!
//! These are the `TK_*` constants that the Lemon parser generator writes to
//! `parse.h` from `parse.y`.  The numeric values matter: the tokenizer and
//! parser compare them (`tokenType >= TK_WINDOW`), and code generation stores
//! some of them in `Expr.op`.  This file was generated from `parse.y` in
//! SQLite 3.54.1 by `tools/codegen/run.sh`; regenerate it if the grammar
//! changes.

/// A token or expression-node code (`TK_*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
#[non_exhaustive]
pub enum Tk {
    /// `TK_SEMI`
    Semi = 1,
    /// `TK_EXPLAIN`
    Explain = 2,
    /// `TK_QUERY`
    Query = 3,
    /// `TK_PLAN`
    Plan = 4,
    /// `TK_BEGIN`
    Begin = 5,
    /// `TK_TRANSACTION`
    Transaction = 6,
    /// `TK_DEFERRED`
    Deferred = 7,
    /// `TK_IMMEDIATE`
    Immediate = 8,
    /// `TK_EXCLUSIVE`
    Exclusive = 9,
    /// `TK_COMMIT`
    Commit = 10,
    /// `TK_END`
    End = 11,
    /// `TK_ROLLBACK`
    Rollback = 12,
    /// `TK_SAVEPOINT`
    Savepoint = 13,
    /// `TK_RELEASE`
    Release = 14,
    /// `TK_TO`
    To = 15,
    /// `TK_TABLE`
    Table = 16,
    /// `TK_CREATE`
    Create = 17,
    /// `TK_IF`
    If = 18,
    /// `TK_NOT`
    Not = 19,
    /// `TK_EXISTS`
    Exists = 20,
    /// `TK_TEMP`
    Temp = 21,
    /// `TK_LP`
    Lp = 22,
    /// `TK_RP`
    Rp = 23,
    /// `TK_AS`
    As = 24,
    /// `TK_COMMA`
    Comma = 25,
    /// `TK_WITHOUT`
    Without = 26,
    /// `TK_ABORT`
    Abort = 27,
    /// `TK_ACTION`
    Action = 28,
    /// `TK_AFTER`
    After = 29,
    /// `TK_ANALYZE`
    Analyze = 30,
    /// `TK_ASC`
    Asc = 31,
    /// `TK_ATTACH`
    Attach = 32,
    /// `TK_BEFORE`
    Before = 33,
    /// `TK_BY`
    By = 34,
    /// `TK_CASCADE`
    Cascade = 35,
    /// `TK_CAST`
    Cast = 36,
    /// `TK_CONFLICT`
    Conflict = 37,
    /// `TK_DATABASE`
    Database = 38,
    /// `TK_DESC`
    Desc = 39,
    /// `TK_DETACH`
    Detach = 40,
    /// `TK_EACH`
    Each = 41,
    /// `TK_FAIL`
    Fail = 42,
    /// `TK_OR`
    Or = 43,
    /// `TK_AND`
    And = 44,
    /// `TK_IS`
    Is = 45,
    /// `TK_ISNOT`
    Isnot = 46,
    /// `TK_MATCH`
    Match = 47,
    /// `TK_LIKE_KW`
    LikeKw = 48,
    /// `TK_BETWEEN`
    Between = 49,
    /// `TK_IN`
    In = 50,
    /// `TK_ISNULL`
    Isnull = 51,
    /// `TK_NOTNULL`
    Notnull = 52,
    /// `TK_NE`
    Ne = 53,
    /// `TK_EQ`
    Eq = 54,
    /// `TK_GT`
    Gt = 55,
    /// `TK_LE`
    Le = 56,
    /// `TK_LT`
    Lt = 57,
    /// `TK_GE`
    Ge = 58,
    /// `TK_ESCAPE`
    Escape = 59,
    /// `TK_ID`
    Id = 60,
    /// `TK_COLUMNKW`
    Columnkw = 61,
    /// `TK_DO`
    Do = 62,
    /// `TK_FOR`
    For = 63,
    /// `TK_IGNORE`
    Ignore = 64,
    /// `TK_INITIALLY`
    Initially = 65,
    /// `TK_INSTEAD`
    Instead = 66,
    /// `TK_NO`
    No = 67,
    /// `TK_KEY`
    Key = 68,
    /// `TK_OF`
    Of = 69,
    /// `TK_OFFSET`
    Offset = 70,
    /// `TK_PRAGMA`
    Pragma = 71,
    /// `TK_RAISE`
    Raise = 72,
    /// `TK_RECURSIVE`
    Recursive = 73,
    /// `TK_REPLACE`
    Replace = 74,
    /// `TK_RESTRICT`
    Restrict = 75,
    /// `TK_ROW`
    Row = 76,
    /// `TK_ROWS`
    Rows = 77,
    /// `TK_TRIGGER`
    Trigger = 78,
    /// `TK_VACUUM`
    Vacuum = 79,
    /// `TK_VIEW`
    View = 80,
    /// `TK_VIRTUAL`
    Virtual = 81,
    /// `TK_WITH`
    With = 82,
    /// `TK_NULLS`
    Nulls = 83,
    /// `TK_FIRST`
    First = 84,
    /// `TK_LAST`
    Last = 85,
    /// `TK_CURRENT`
    Current = 86,
    /// `TK_FOLLOWING`
    Following = 87,
    /// `TK_PARTITION`
    Partition = 88,
    /// `TK_PRECEDING`
    Preceding = 89,
    /// `TK_RANGE`
    Range = 90,
    /// `TK_UNBOUNDED`
    Unbounded = 91,
    /// `TK_EXCLUDE`
    Exclude = 92,
    /// `TK_GROUPS`
    Groups = 93,
    /// `TK_OTHERS`
    Others = 94,
    /// `TK_TIES`
    Ties = 95,
    /// `TK_GENERATED`
    Generated = 96,
    /// `TK_ALWAYS`
    Always = 97,
    /// `TK_MATERIALIZED`
    Materialized = 98,
    /// `TK_REINDEX`
    Reindex = 99,
    /// `TK_RENAME`
    Rename = 100,
    /// `TK_CTIME_KW`
    CtimeKw = 101,
    /// `TK_ANY`
    Any = 102,
    /// `TK_BITAND`
    Bitand = 103,
    /// `TK_BITOR`
    Bitor = 104,
    /// `TK_LSHIFT`
    Lshift = 105,
    /// `TK_RSHIFT`
    Rshift = 106,
    /// `TK_PLUS`
    Plus = 107,
    /// `TK_MINUS`
    Minus = 108,
    /// `TK_STAR`
    Star = 109,
    /// `TK_SLASH`
    Slash = 110,
    /// `TK_REM`
    Rem = 111,
    /// `TK_CONCAT`
    Concat = 112,
    /// `TK_PTR`
    Ptr = 113,
    /// `TK_COLLATE`
    Collate = 114,
    /// `TK_BITNOT`
    Bitnot = 115,
    /// `TK_ON`
    On = 116,
    /// `TK_INDEXED`
    Indexed = 117,
    /// `TK_STRING`
    String = 118,
    /// `TK_JOIN_KW`
    JoinKw = 119,
    /// `TK_CONSTRAINT`
    Constraint = 120,
    /// `TK_DEFAULT`
    Default = 121,
    /// `TK_NULL`
    Null = 122,
    /// `TK_PRIMARY`
    Primary = 123,
    /// `TK_UNIQUE`
    Unique = 124,
    /// `TK_CHECK`
    Check = 125,
    /// `TK_REFERENCES`
    References = 126,
    /// `TK_AUTOINCR`
    Autoincr = 127,
    /// `TK_INSERT`
    Insert = 128,
    /// `TK_DELETE`
    Delete = 129,
    /// `TK_UPDATE`
    Update = 130,
    /// `TK_SET`
    Set = 131,
    /// `TK_DEFERRABLE`
    Deferrable = 132,
    /// `TK_FOREIGN`
    Foreign = 133,
    /// `TK_DROP`
    Drop = 134,
    /// `TK_UNION`
    Union = 135,
    /// `TK_ALL`
    All = 136,
    /// `TK_EXCEPT`
    Except = 137,
    /// `TK_INTERSECT`
    Intersect = 138,
    /// `TK_SELECT`
    Select = 139,
    /// `TK_VALUES`
    Values = 140,
    /// `TK_DISTINCT`
    Distinct = 141,
    /// `TK_DOT`
    Dot = 142,
    /// `TK_FROM`
    From = 143,
    /// `TK_JOIN`
    Join = 144,
    /// `TK_USING`
    Using = 145,
    /// `TK_ORDER`
    Order = 146,
    /// `TK_GROUP`
    Group = 147,
    /// `TK_HAVING`
    Having = 148,
    /// `TK_LIMIT`
    Limit = 149,
    /// `TK_WHERE`
    Where = 150,
    /// `TK_RETURNING`
    Returning = 151,
    /// `TK_INTO`
    Into = 152,
    /// `TK_NOTHING`
    Nothing = 153,
    /// `TK_FLOAT`
    Float = 154,
    /// `TK_BLOB`
    Blob = 155,
    /// `TK_INTEGER`
    Integer = 156,
    /// `TK_VARIABLE`
    Variable = 157,
    /// `TK_CASE`
    Case = 158,
    /// `TK_WHEN`
    When = 159,
    /// `TK_THEN`
    Then = 160,
    /// `TK_ELSE`
    Else = 161,
    /// `TK_INDEX`
    Index = 162,
    /// `TK_ALTER`
    Alter = 163,
    /// `TK_ADD`
    Add = 164,
    /// `TK_WINDOW`
    Window = 165,
    /// `TK_OVER`
    Over = 166,
    /// `TK_FILTER`
    Filter = 167,
    /// `TK_COLUMN`
    Column = 168,
    /// `TK_AGG_FUNCTION`
    AggFunction = 169,
    /// `TK_AGG_COLUMN`
    AggColumn = 170,
    /// `TK_TRUEFALSE`
    Truefalse = 171,
    /// `TK_FUNCTION`
    Function = 172,
    /// `TK_UPLUS`
    Uplus = 173,
    /// `TK_UMINUS`
    Uminus = 174,
    /// `TK_TRUTH`
    Truth = 175,
    /// `TK_REGISTER`
    Register = 176,
    /// `TK_VECTOR`
    Vector = 177,
    /// `TK_SELECT_COLUMN`
    SelectColumn = 178,
    /// `TK_IF_NULL_ROW`
    IfNullRow = 179,
    /// `TK_ASTERISK`
    Asterisk = 180,
    /// `TK_SPAN`
    Span = 181,
    /// `TK_ERROR`
    Error = 182,
    /// `TK_QNUMBER`
    Qnumber = 183,
    /// `TK_SPACE`
    Space = 184,
    /// `TK_COMMENT`
    Comment = 185,
    /// `TK_ILLEGAL`
    Illegal = 186,
}

impl Tk {
    /// Every token code, in numeric order.
    pub const ALL: [Tk; 186] = [
        Tk::Semi,
        Tk::Explain,
        Tk::Query,
        Tk::Plan,
        Tk::Begin,
        Tk::Transaction,
        Tk::Deferred,
        Tk::Immediate,
        Tk::Exclusive,
        Tk::Commit,
        Tk::End,
        Tk::Rollback,
        Tk::Savepoint,
        Tk::Release,
        Tk::To,
        Tk::Table,
        Tk::Create,
        Tk::If,
        Tk::Not,
        Tk::Exists,
        Tk::Temp,
        Tk::Lp,
        Tk::Rp,
        Tk::As,
        Tk::Comma,
        Tk::Without,
        Tk::Abort,
        Tk::Action,
        Tk::After,
        Tk::Analyze,
        Tk::Asc,
        Tk::Attach,
        Tk::Before,
        Tk::By,
        Tk::Cascade,
        Tk::Cast,
        Tk::Conflict,
        Tk::Database,
        Tk::Desc,
        Tk::Detach,
        Tk::Each,
        Tk::Fail,
        Tk::Or,
        Tk::And,
        Tk::Is,
        Tk::Isnot,
        Tk::Match,
        Tk::LikeKw,
        Tk::Between,
        Tk::In,
        Tk::Isnull,
        Tk::Notnull,
        Tk::Ne,
        Tk::Eq,
        Tk::Gt,
        Tk::Le,
        Tk::Lt,
        Tk::Ge,
        Tk::Escape,
        Tk::Id,
        Tk::Columnkw,
        Tk::Do,
        Tk::For,
        Tk::Ignore,
        Tk::Initially,
        Tk::Instead,
        Tk::No,
        Tk::Key,
        Tk::Of,
        Tk::Offset,
        Tk::Pragma,
        Tk::Raise,
        Tk::Recursive,
        Tk::Replace,
        Tk::Restrict,
        Tk::Row,
        Tk::Rows,
        Tk::Trigger,
        Tk::Vacuum,
        Tk::View,
        Tk::Virtual,
        Tk::With,
        Tk::Nulls,
        Tk::First,
        Tk::Last,
        Tk::Current,
        Tk::Following,
        Tk::Partition,
        Tk::Preceding,
        Tk::Range,
        Tk::Unbounded,
        Tk::Exclude,
        Tk::Groups,
        Tk::Others,
        Tk::Ties,
        Tk::Generated,
        Tk::Always,
        Tk::Materialized,
        Tk::Reindex,
        Tk::Rename,
        Tk::CtimeKw,
        Tk::Any,
        Tk::Bitand,
        Tk::Bitor,
        Tk::Lshift,
        Tk::Rshift,
        Tk::Plus,
        Tk::Minus,
        Tk::Star,
        Tk::Slash,
        Tk::Rem,
        Tk::Concat,
        Tk::Ptr,
        Tk::Collate,
        Tk::Bitnot,
        Tk::On,
        Tk::Indexed,
        Tk::String,
        Tk::JoinKw,
        Tk::Constraint,
        Tk::Default,
        Tk::Null,
        Tk::Primary,
        Tk::Unique,
        Tk::Check,
        Tk::References,
        Tk::Autoincr,
        Tk::Insert,
        Tk::Delete,
        Tk::Update,
        Tk::Set,
        Tk::Deferrable,
        Tk::Foreign,
        Tk::Drop,
        Tk::Union,
        Tk::All,
        Tk::Except,
        Tk::Intersect,
        Tk::Select,
        Tk::Values,
        Tk::Distinct,
        Tk::Dot,
        Tk::From,
        Tk::Join,
        Tk::Using,
        Tk::Order,
        Tk::Group,
        Tk::Having,
        Tk::Limit,
        Tk::Where,
        Tk::Returning,
        Tk::Into,
        Tk::Nothing,
        Tk::Float,
        Tk::Blob,
        Tk::Integer,
        Tk::Variable,
        Tk::Case,
        Tk::When,
        Tk::Then,
        Tk::Else,
        Tk::Index,
        Tk::Alter,
        Tk::Add,
        Tk::Window,
        Tk::Over,
        Tk::Filter,
        Tk::Column,
        Tk::AggFunction,
        Tk::AggColumn,
        Tk::Truefalse,
        Tk::Function,
        Tk::Uplus,
        Tk::Uminus,
        Tk::Truth,
        Tk::Register,
        Tk::Vector,
        Tk::SelectColumn,
        Tk::IfNullRow,
        Tk::Asterisk,
        Tk::Span,
        Tk::Error,
        Tk::Qnumber,
        Tk::Space,
        Tk::Comment,
        Tk::Illegal,
    ];

    /// The numeric `TK_*` value.
    #[inline]
    pub fn code(self) -> u8 {
        self as u8
    }

    /// Look up a token by its numeric value.
    pub fn from_code(code: u8) -> Option<Tk> {
        Self::ALL.get(usize::from(code).checked_sub(1)?).copied()
    }

    /// The name without the `TK_` prefix, as in `parse.h`.
    pub fn name(self) -> &'static str {
        match self {
            Tk::Semi => "SEMI",
            Tk::Explain => "EXPLAIN",
            Tk::Query => "QUERY",
            Tk::Plan => "PLAN",
            Tk::Begin => "BEGIN",
            Tk::Transaction => "TRANSACTION",
            Tk::Deferred => "DEFERRED",
            Tk::Immediate => "IMMEDIATE",
            Tk::Exclusive => "EXCLUSIVE",
            Tk::Commit => "COMMIT",
            Tk::End => "END",
            Tk::Rollback => "ROLLBACK",
            Tk::Savepoint => "SAVEPOINT",
            Tk::Release => "RELEASE",
            Tk::To => "TO",
            Tk::Table => "TABLE",
            Tk::Create => "CREATE",
            Tk::If => "IF",
            Tk::Not => "NOT",
            Tk::Exists => "EXISTS",
            Tk::Temp => "TEMP",
            Tk::Lp => "LP",
            Tk::Rp => "RP",
            Tk::As => "AS",
            Tk::Comma => "COMMA",
            Tk::Without => "WITHOUT",
            Tk::Abort => "ABORT",
            Tk::Action => "ACTION",
            Tk::After => "AFTER",
            Tk::Analyze => "ANALYZE",
            Tk::Asc => "ASC",
            Tk::Attach => "ATTACH",
            Tk::Before => "BEFORE",
            Tk::By => "BY",
            Tk::Cascade => "CASCADE",
            Tk::Cast => "CAST",
            Tk::Conflict => "CONFLICT",
            Tk::Database => "DATABASE",
            Tk::Desc => "DESC",
            Tk::Detach => "DETACH",
            Tk::Each => "EACH",
            Tk::Fail => "FAIL",
            Tk::Or => "OR",
            Tk::And => "AND",
            Tk::Is => "IS",
            Tk::Isnot => "ISNOT",
            Tk::Match => "MATCH",
            Tk::LikeKw => "LIKE_KW",
            Tk::Between => "BETWEEN",
            Tk::In => "IN",
            Tk::Isnull => "ISNULL",
            Tk::Notnull => "NOTNULL",
            Tk::Ne => "NE",
            Tk::Eq => "EQ",
            Tk::Gt => "GT",
            Tk::Le => "LE",
            Tk::Lt => "LT",
            Tk::Ge => "GE",
            Tk::Escape => "ESCAPE",
            Tk::Id => "ID",
            Tk::Columnkw => "COLUMNKW",
            Tk::Do => "DO",
            Tk::For => "FOR",
            Tk::Ignore => "IGNORE",
            Tk::Initially => "INITIALLY",
            Tk::Instead => "INSTEAD",
            Tk::No => "NO",
            Tk::Key => "KEY",
            Tk::Of => "OF",
            Tk::Offset => "OFFSET",
            Tk::Pragma => "PRAGMA",
            Tk::Raise => "RAISE",
            Tk::Recursive => "RECURSIVE",
            Tk::Replace => "REPLACE",
            Tk::Restrict => "RESTRICT",
            Tk::Row => "ROW",
            Tk::Rows => "ROWS",
            Tk::Trigger => "TRIGGER",
            Tk::Vacuum => "VACUUM",
            Tk::View => "VIEW",
            Tk::Virtual => "VIRTUAL",
            Tk::With => "WITH",
            Tk::Nulls => "NULLS",
            Tk::First => "FIRST",
            Tk::Last => "LAST",
            Tk::Current => "CURRENT",
            Tk::Following => "FOLLOWING",
            Tk::Partition => "PARTITION",
            Tk::Preceding => "PRECEDING",
            Tk::Range => "RANGE",
            Tk::Unbounded => "UNBOUNDED",
            Tk::Exclude => "EXCLUDE",
            Tk::Groups => "GROUPS",
            Tk::Others => "OTHERS",
            Tk::Ties => "TIES",
            Tk::Generated => "GENERATED",
            Tk::Always => "ALWAYS",
            Tk::Materialized => "MATERIALIZED",
            Tk::Reindex => "REINDEX",
            Tk::Rename => "RENAME",
            Tk::CtimeKw => "CTIME_KW",
            Tk::Any => "ANY",
            Tk::Bitand => "BITAND",
            Tk::Bitor => "BITOR",
            Tk::Lshift => "LSHIFT",
            Tk::Rshift => "RSHIFT",
            Tk::Plus => "PLUS",
            Tk::Minus => "MINUS",
            Tk::Star => "STAR",
            Tk::Slash => "SLASH",
            Tk::Rem => "REM",
            Tk::Concat => "CONCAT",
            Tk::Ptr => "PTR",
            Tk::Collate => "COLLATE",
            Tk::Bitnot => "BITNOT",
            Tk::On => "ON",
            Tk::Indexed => "INDEXED",
            Tk::String => "STRING",
            Tk::JoinKw => "JOIN_KW",
            Tk::Constraint => "CONSTRAINT",
            Tk::Default => "DEFAULT",
            Tk::Null => "NULL",
            Tk::Primary => "PRIMARY",
            Tk::Unique => "UNIQUE",
            Tk::Check => "CHECK",
            Tk::References => "REFERENCES",
            Tk::Autoincr => "AUTOINCR",
            Tk::Insert => "INSERT",
            Tk::Delete => "DELETE",
            Tk::Update => "UPDATE",
            Tk::Set => "SET",
            Tk::Deferrable => "DEFERRABLE",
            Tk::Foreign => "FOREIGN",
            Tk::Drop => "DROP",
            Tk::Union => "UNION",
            Tk::All => "ALL",
            Tk::Except => "EXCEPT",
            Tk::Intersect => "INTERSECT",
            Tk::Select => "SELECT",
            Tk::Values => "VALUES",
            Tk::Distinct => "DISTINCT",
            Tk::Dot => "DOT",
            Tk::From => "FROM",
            Tk::Join => "JOIN",
            Tk::Using => "USING",
            Tk::Order => "ORDER",
            Tk::Group => "GROUP",
            Tk::Having => "HAVING",
            Tk::Limit => "LIMIT",
            Tk::Where => "WHERE",
            Tk::Returning => "RETURNING",
            Tk::Into => "INTO",
            Tk::Nothing => "NOTHING",
            Tk::Float => "FLOAT",
            Tk::Blob => "BLOB",
            Tk::Integer => "INTEGER",
            Tk::Variable => "VARIABLE",
            Tk::Case => "CASE",
            Tk::When => "WHEN",
            Tk::Then => "THEN",
            Tk::Else => "ELSE",
            Tk::Index => "INDEX",
            Tk::Alter => "ALTER",
            Tk::Add => "ADD",
            Tk::Window => "WINDOW",
            Tk::Over => "OVER",
            Tk::Filter => "FILTER",
            Tk::Column => "COLUMN",
            Tk::AggFunction => "AGG_FUNCTION",
            Tk::AggColumn => "AGG_COLUMN",
            Tk::Truefalse => "TRUEFALSE",
            Tk::Function => "FUNCTION",
            Tk::Uplus => "UPLUS",
            Tk::Uminus => "UMINUS",
            Tk::Truth => "TRUTH",
            Tk::Register => "REGISTER",
            Tk::Vector => "VECTOR",
            Tk::SelectColumn => "SELECT_COLUMN",
            Tk::IfNullRow => "IF_NULL_ROW",
            Tk::Asterisk => "ASTERISK",
            Tk::Span => "SPAN",
            Tk::Error => "ERROR",
            Tk::Qnumber => "QNUMBER",
            Tk::Space => "SPACE",
            Tk::Comment => "COMMENT",
            Tk::Illegal => "ILLEGAL",
        }
    }

    /// `sqlite3ParserFallback`: keywords that the grammar lets fall back to
    /// an identifier (`%fallback ID ...` in `parse.y`).
    pub fn falls_back_to_id(self) -> bool {
        matches!(
            self,
            Tk::Explain
                | Tk::Query
                | Tk::Plan
                | Tk::Begin
                | Tk::Deferred
                | Tk::Immediate
                | Tk::Exclusive
                | Tk::End
                | Tk::Rollback
                | Tk::Savepoint
                | Tk::Release
                | Tk::If
                | Tk::Temp
                | Tk::Without
                | Tk::Abort
                | Tk::Action
                | Tk::After
                | Tk::Analyze
                | Tk::Asc
                | Tk::Attach
                | Tk::Before
                | Tk::By
                | Tk::Cascade
                | Tk::Cast
                | Tk::Conflict
                | Tk::Database
                | Tk::Desc
                | Tk::Detach
                | Tk::Each
                | Tk::Fail
                | Tk::Match
                | Tk::LikeKw
                | Tk::Columnkw
                | Tk::Do
                | Tk::For
                | Tk::Ignore
                | Tk::Initially
                | Tk::Instead
                | Tk::No
                | Tk::Key
                | Tk::Of
                | Tk::Offset
                | Tk::Pragma
                | Tk::Raise
                | Tk::Recursive
                | Tk::Replace
                | Tk::Restrict
                | Tk::Row
                | Tk::Rows
                | Tk::Trigger
                | Tk::Vacuum
                | Tk::View
                | Tk::Virtual
                | Tk::With
                | Tk::Nulls
                | Tk::First
                | Tk::Last
                | Tk::Current
                | Tk::Following
                | Tk::Partition
                | Tk::Preceding
                | Tk::Range
                | Tk::Unbounded
                | Tk::Exclude
                | Tk::Groups
                | Tk::Others
                | Tk::Ties
                | Tk::Generated
                | Tk::Always
                | Tk::Materialized
                | Tk::Reindex
                | Tk::Rename
                | Tk::CtimeKw
        )
    }
}
