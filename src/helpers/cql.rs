//! Lexical helpers for CQL scripts.

/// Splits a CQL script into statements on `;`.
///
/// Semicolons inside string literals (`'...'`, with `''` as an escaped quote), quoted
/// identifiers (`"..."`, with `""` as an escaped quote), `$$`-quoted bodies and comments
/// (`--` and `//` to the end of the line, `/* ... */`) do not split. Each statement is
/// trimmed of surrounding ASCII whitespace (the only whitespace CQL recognises); statements
/// that contain nothing but whitespace and comments are dropped. An unterminated literal or
/// comment extends to the end of the input.
pub(crate) fn split_statements(cql: &str) -> impl Iterator<Item = &str> {
    let bytes = cql.as_bytes();
    let len = bytes.len();
    // Every delimiter is ASCII, so byte indices next to a delimiter are always char
    // boundaries and slicing `cql` at them is safe.
    let skip_past = |from: usize, pat: &str| cql[from..].find(pat).map_or(len, |p| from + p + pat.len());

    let mut statements = Vec::new();
    let mut start = 0;
    let mut has_code = false;
    let mut i = 0;
    while i < len {
        let next = bytes.get(i + 1).copied();
        match (bytes[i], next) {
            (quote @ (b'\'' | b'"'), _) => {
                has_code = true;
                i = skip_quoted(bytes, i + 1, quote);
            }
            (b'$', Some(b'$')) => {
                has_code = true;
                i = skip_past(i + 2, "$$");
            }
            (b'-', Some(b'-')) | (b'/', Some(b'/')) => i = skip_past(i + 2, "\n"),
            (b'/', Some(b'*')) => i = skip_past(i + 2, "*/"),
            (b';', _) => {
                if has_code {
                    statements.push(trim_ascii(&cql[start..i]));
                }
                start = i + 1;
                has_code = false;
                i += 1;
            }
            (c, _) => {
                has_code |= !c.is_ascii_whitespace();
                i += 1;
            }
        }
    }
    if has_code {
        statements.push(trim_ascii(&cql[start..]));
    }
    statements.into_iter()
}

fn trim_ascii(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_ascii_whitespace())
}

/// Returns the index just past the closing `quote` of a literal whose content starts at
/// `from`, treating a doubled quote as an escaped quote. Returns `bytes.len()` if the
/// literal is unterminated.
fn skip_quoted(bytes: &[u8], from: usize, quote: u8) -> usize {
    let mut i = from;
    while i < bytes.len() {
        if bytes[i] == quote {
            if bytes.get(i + 1) == Some(&quote) {
                i += 2;
                continue;
            }
            return i + 1;
        }
        i += 1;
    }
    bytes.len()
}

#[cfg(test)]
mod tests {
    use super::{split_statements, trim_ascii};
    use rstest::rstest;

    fn split(cql: &str) -> Vec<&str> {
        split_statements(cql).collect()
    }

    #[rstest]
    // separators and whitespace
    #[case::empty("", &[])]
    #[case::whitespace_only(" \t\r\n ", &[])]
    #[case::semicolons_only(";;; ;\n;", &[])]
    #[case::single_without_semicolon("SELECT 1", &["SELECT 1"])]
    #[case::single_with_semicolon("SELECT 1;", &["SELECT 1"])]
    #[case::two_statements("SELECT 1; SELECT 2", &["SELECT 1", "SELECT 2"])]
    #[case::empty_statements_between("SELECT 1;;  ;SELECT 2;", &["SELECT 1", "SELECT 2"])]
    #[case::surrounding_whitespace_trimmed("  \n SELECT 1 \t;\r\n  SELECT 2  ", &["SELECT 1", "SELECT 2"])]
    #[case::inner_whitespace_kept("SELECT a,\n       b\nFROM t;", &["SELECT a,\n       b\nFROM t"])]
    #[case::crlf_line_endings("SELECT 1;\r\nSELECT 2;\r\n", &["SELECT 1", "SELECT 2"])]
    // single-quoted string literals
    #[case::string_with_semicolon("INSERT INTO t (a) VALUES ('x;y'); SELECT 1", &["INSERT INTO t (a) VALUES ('x;y')", "SELECT 1"])]
    #[case::string_empty("INSERT INTO t (a) VALUES (''); SELECT 1", &["INSERT INTO t (a) VALUES ('')", "SELECT 1"])]
    #[case::string_escaped_quote("VALUES ('it''s;'); SELECT 1", &["VALUES ('it''s;')", "SELECT 1"])]
    #[case::string_only_escaped_quote("VALUES (''''); SELECT 1", &["VALUES ('''')", "SELECT 1"])]
    #[case::string_ends_with_escaped_quote("VALUES ('a'''); SELECT 1", &["VALUES ('a''')", "SELECT 1"])]
    #[case::adjacent_strings("VALUES ('a;','b;'); SELECT 1", &["VALUES ('a;','b;')", "SELECT 1"])]
    #[case::string_with_double_quote("VALUES ('say \"hi;\"'); SELECT 1", &["VALUES ('say \"hi;\"')", "SELECT 1"])]
    #[case::string_with_dollars("VALUES ('$$;'); SELECT 1", &["VALUES ('$$;')", "SELECT 1"])]
    #[case::string_with_comment_markers("VALUES ('-- ; // ; /* ;'); SELECT 1", &["VALUES ('-- ; // ; /* ;')", "SELECT 1"])]
    #[case::string_with_newline("VALUES ('a\n;b'); SELECT 1", &["VALUES ('a\n;b')", "SELECT 1"])]
    #[case::string_is_whole_statement("'just a string'; SELECT 1", &["'just a string'", "SELECT 1"])]
    // double-quoted identifiers
    #[case::identifier_with_semicolon(r#"CREATE TABLE "we;ird" (id int PRIMARY KEY); SELECT 1"#, &[r#"CREATE TABLE "we;ird" (id int PRIMARY KEY)"#, "SELECT 1"])]
    #[case::identifier_escaped_quote(r#"SELECT "a"";b" FROM t; SELECT 1"#, &[r#"SELECT "a"";b" FROM t"#, "SELECT 1"])]
    #[case::identifier_with_single_quote(r#"SELECT "it's;" FROM t; SELECT 1"#, &[r#"SELECT "it's;" FROM t"#, "SELECT 1"])]
    #[case::identifier_with_comment_markers(r#"SELECT "--;/*" FROM t; SELECT 1"#, &[r#"SELECT "--;/*" FROM t"#, "SELECT 1"])]
    // $$-quoted bodies
    #[case::dollar_body_with_semicolons("AS $$ a; b; $$; SELECT 1", &["AS $$ a; b; $$", "SELECT 1"])]
    #[case::dollar_body_empty("AS $$$$; SELECT 1", &["AS $$$$", "SELECT 1"])]
    #[case::dollar_body_with_quotes("AS $$ 'it;s' \"x;\" $$; SELECT 1", &["AS $$ 'it;s' \"x;\" $$", "SELECT 1"])]
    #[case::dollar_body_with_comment_markers("AS $$ -- ; /* ; $$; SELECT 1", &["AS $$ -- ; /* ; $$", "SELECT 1"])]
    #[case::dollar_body_with_single_dollar("AS $$ a$b; $$; SELECT 1", &["AS $$ a$b; $$", "SELECT 1"])]
    #[case::three_dollars_open_then_close("AS $$$ x; $$; SELECT 1", &["AS $$$ x; $$", "SELECT 1"])]
    #[case::single_dollar_is_code("SELECT $; SELECT 1", &["SELECT $", "SELECT 1"])]
    // line comments
    #[case::dash_comment_with_semicolon("SELECT 1 -- a; b\n; SELECT 2", &["SELECT 1 -- a; b", "SELECT 2"])]
    #[case::slash_comment_with_semicolon("SELECT 1 // a; b\n; SELECT 2", &["SELECT 1 // a; b", "SELECT 2"])]
    #[case::comment_with_quote("SELECT 1; -- don't\nSELECT 2", &["SELECT 1", "-- don't\nSELECT 2"])]
    #[case::comment_with_dollars("SELECT 1; -- $$\nSELECT 2; SELECT 3", &["SELECT 1", "-- $$\nSELECT 2", "SELECT 3"])]
    #[case::comment_with_block_start("SELECT 1; -- /*\nSELECT 2; SELECT 3", &["SELECT 1", "-- /*\nSELECT 2", "SELECT 3"])]
    #[case::comment_at_end_without_newline("SELECT 1; -- bye;", &["SELECT 1"])]
    #[case::comment_ends_at_crlf("SELECT 1 -- a;\r\n; SELECT 2", &["SELECT 1 -- a;", "SELECT 2"])]
    #[case::comment_only_statement_dropped("-- only; a comment\n;SELECT 1", &["SELECT 1"])]
    #[case::leading_comment_kept_with_statement("-- create t\nCREATE TABLE t (id int PRIMARY KEY)", &["-- create t\nCREATE TABLE t (id int PRIMARY KEY)"])]
    #[case::single_dash_is_code("SELECT -1; SELECT 2", &["SELECT -1", "SELECT 2"])]
    #[case::single_slash_is_code("SELECT a / b; SELECT 2", &["SELECT a / b", "SELECT 2"])]
    // block comments
    #[case::block_comment_with_semicolon("SELECT /* a; b */ 1; SELECT 2", &["SELECT /* a; b */ 1", "SELECT 2"])]
    #[case::block_comment_multiline("SELECT 1 /* a;\n b; */; SELECT 2", &["SELECT 1 /* a;\n b; */", "SELECT 2"])]
    #[case::block_comment_with_quotes("SELECT 1 /* it's \"x\" $$ */; SELECT 2", &["SELECT 1 /* it's \"x\" $$ */", "SELECT 2"])]
    #[case::block_comment_only_statement_dropped("/* nothing; here */; SELECT 1", &["SELECT 1"])]
    #[case::block_comments_do_not_nest("/* a /* b */ SELECT 1; SELECT 2", &["/* a /* b */ SELECT 1", "SELECT 2"])]
    #[case::block_slash_star_slash_is_not_closed("/*/ ; */ SELECT 1", &["/*/ ; */ SELECT 1"])]
    #[case::stray_block_end_is_code("SELECT 1 */; SELECT 2", &["SELECT 1 */", "SELECT 2"])]
    // unterminated constructs extend to the end
    #[case::unterminated_string("SELECT 'abc; SELECT 2", &["SELECT 'abc; SELECT 2"])]
    #[case::unterminated_string_after_escape("SELECT 'a''; SELECT 2", &["SELECT 'a''; SELECT 2"])]
    #[case::unterminated_identifier("SELECT \"abc; SELECT 2", &["SELECT \"abc; SELECT 2"])]
    #[case::unterminated_dollar_body("AS $$ a; b", &["AS $$ a; b"])]
    #[case::unterminated_block_comment_after_code("SELECT 1 /* a; b", &["SELECT 1 /* a; b"])]
    #[case::unterminated_block_comment_only("/* a; b", &[])]
    #[case::lone_quote("'", &["'"])]
    #[case::lone_double_quote("\"", &["\""])]
    #[case::lone_dollar("$", &["$"])]
    #[case::lone_dash("-", &["-"])]
    #[case::lone_slash("/", &["/"])]
    #[case::two_dollars("$$", &["$$"])]
    // non-ASCII text
    #[case::unicode_in_string("VALUES ('日本;語'); SELECT 1", &["VALUES ('日本;語')", "SELECT 1"])]
    #[case::unicode_in_identifier("SELECT \"ñ;ü\" FROM t; SELECT 1", &["SELECT \"ñ;ü\" FROM t", "SELECT 1"])]
    #[case::unicode_in_comment("SELECT 1 -- café; ☕\n; SELECT 2", &["SELECT 1 -- café; ☕", "SELECT 2"])]
    #[case::unicode_outside_literals("SELECT ü; SELECT ✓", &["SELECT ü", "SELECT ✓"])]
    #[case::unicode_whitespace_is_code("\u{a0};SELECT 1", &["\u{a0}", "SELECT 1"])]
    #[case::unicode_whitespace_is_not_trimmed("\u{a0}SELECT 1\u{2003};", &["\u{a0}SELECT 1\u{2003}"])]
    fn splits_statements(#[case] input: &str, #[case] expected: &[&str]) {
        // Given
        let cql = input;

        // When
        let statements = split(cql);

        // Then
        assert_eq!(statements, expected, "input: {cql:?}");
    }

    #[test]
    fn splits_describe_keyspace_style_script() {
        // Given
        let udf = "CREATE FUNCTION ks.add_one(x int)\n    RETURNS NULL ON NULL INPUT\n    RETURNS int\n    LANGUAGE lua\n    AS $$ local y = x; return y + 1; $$";
        let table = "CREATE TABLE ks.users (\n    id uuid PRIMARY KEY,\n    \"display;name\" text\n) WITH comment = 'users; v1'\n    AND default_time_to_live = 0";
        let index = "CREATE INDEX users_name_idx ON ks.users (\"display;name\")";
        let script = format!("/* exported; by cqlsh */\n\n{udf};\n\n-- users table;\n{table};\n\n{index};\n");

        // When
        let statements = split(&script);

        // Then
        assert_eq!(
            statements,
            [&format!("/* exported; by cqlsh */\n\n{udf}"), &format!("-- users table;\n{table}"), index]
        );
    }

    #[test]
    fn every_statement_is_a_trimmed_non_empty_slice_of_the_input() {
        // Given
        let script = " SELECT 'a;b' ; -- x;\n /* y; */ SELECT \"c;d\" ;; AS $$ e; $$ ; ";

        // When
        let statements = split(script);

        // Then
        assert_eq!(statements.len(), 3);
        for statement in statements {
            assert!(!statement.is_empty());
            assert_eq!(statement, trim_ascii(statement));
            let offset = statement.as_ptr() as usize - script.as_ptr() as usize;
            assert_eq!(&script[offset..offset + statement.len()], statement);
        }
    }

    /// Independent, character-based reference implementation used for differential testing.
    fn reference_split(cql: &str) -> Vec<&str> {
        #[derive(Clone, Copy)]
        enum State {
            Code,
            Single,
            Double,
            Dollar,
            LineComment,
            BlockComment,
        }

        let chars: Vec<(usize, char)> = cql.char_indices().collect();
        let at = |k: usize| chars.get(k).map(|&(_, c)| c);
        let mut out = Vec::new();
        let mut state = State::Code;
        let mut start = 0;
        let mut has_code = false;
        let mut k = 0;
        while let Some(c) = at(k) {
            let next = at(k + 1);
            let mut step = 1;
            state = match (state, c, next) {
                (State::Code, '\'', _) => {
                    has_code = true;
                    State::Single
                }
                (State::Code, '"', _) => {
                    has_code = true;
                    State::Double
                }
                (State::Code, '$', Some('$')) => {
                    has_code = true;
                    step = 2;
                    State::Dollar
                }
                (State::Code, '-', Some('-')) | (State::Code, '/', Some('/')) => {
                    step = 2;
                    State::LineComment
                }
                (State::Code, '/', Some('*')) => {
                    step = 2;
                    State::BlockComment
                }
                (State::Code, ';', _) => {
                    let pos = chars[k].0;
                    if has_code {
                        out.push(trim_ascii(&cql[start..pos]));
                    }
                    start = pos + 1;
                    has_code = false;
                    State::Code
                }
                (State::Code, c, _) => {
                    has_code |= !c.is_ascii_whitespace();
                    State::Code
                }
                (State::Single, '\'', Some('\'')) | (State::Double, '"', Some('"')) => {
                    step = 2;
                    state
                }
                (State::Dollar, '$', Some('$')) | (State::BlockComment, '*', Some('/')) => {
                    step = 2;
                    State::Code
                }
                (State::Single, '\'', _) | (State::Double, '"', _) | (State::LineComment, '\n', _) => State::Code,
                (s, _, _) => s,
            };
            k += step;
        }
        if has_code {
            out.push(trim_ascii(&cql[start..]));
        }
        out
    }

    /// Deterministic xorshift generator, so failures are reproducible without extra crates.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn below(&mut self, n: usize) -> usize {
            usize::try_from(self.next() % n as u64).unwrap_or(0)
        }
    }

    #[test]
    fn matches_reference_implementation_on_generated_scripts() {
        // Given
        let fragments = [
            "SELECT", " ", "\n", "\r\n", "\t", ";", "'", "''", "\"", "\"\"", "$", "$$", "-", "--", "/", "//", "*",
            "/*", "*/", "a", "1", "é", "日", "(", ")", ",",
        ];
        let mut rng = Rng(0x5eed_cafe_f00d_1234);

        for case in 0..20_000 {
            let length = rng.below(24);
            let script: String = (0..length).map(|_| fragments[rng.below(fragments.len())]).collect();

            // When
            let actual = split(&script);

            // Then
            assert_eq!(actual, reference_split(&script), "case {case}, input: {script:?}");
        }
    }

    #[test]
    fn never_panics_on_any_prefix_of_a_tricky_script() {
        // Given
        let script = "SELECT 'a'';b' -- c;\n/* d; */ \"e\"\";f\" $$ g; $$ ; ü/ü-ü$ü*/";

        for end in (0..=script.len()).filter(|&end| script.is_char_boundary(end)) {
            // When
            let statements = split(&script[..end]);

            // Then
            assert!(statements.iter().all(|s| !s.is_empty() && *s == trim_ascii(s)));
        }
    }
}
