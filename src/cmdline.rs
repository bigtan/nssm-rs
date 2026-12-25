//! Command line splitting and quoting compatible with Windows
//! `CommandLineToArgvW` / MSVCRT rules.
//!
//! `parse_command_line` and `quote_argument`/`join_arguments` are exact
//! inverses across arbitrary strings: arguments joined with `join_arguments`
//! survive a round trip through `parse_command_line`, including empty
//! arguments, embedded whitespace, embedded quotes, and trailing backslashes
//! (such as `C:\Program Files\`).

/// Split a Windows command line into individual arguments using MSVCRT /
/// `CommandLineToArgvW` backslash and quote rules.
#[must_use]
pub fn parse_command_line(input: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current_arg = String::new();
    let mut in_quotes = false;
    let mut has_arg = false;
    let mut backslashes = 0usize;

    for ch in input.chars() {
        match ch {
            '\\' => {
                backslashes += 1;
                has_arg = true;
            }
            '"' => {
                current_arg.extend(std::iter::repeat_n('\\', backslashes / 2));
                if backslashes % 2 == 0 {
                    in_quotes = !in_quotes;
                } else {
                    current_arg.push('"');
                }
                backslashes = 0;
                has_arg = true;
            }
            ' ' | '\t' | '\r' | '\n' if !in_quotes => {
                if backslashes > 0 {
                    current_arg.extend(std::iter::repeat_n('\\', backslashes));
                    backslashes = 0;
                }
                if has_arg {
                    args.push(std::mem::take(&mut current_arg));
                    has_arg = false;
                }
            }
            _ => {
                if backslashes > 0 {
                    current_arg.extend(std::iter::repeat_n('\\', backslashes));
                    backslashes = 0;
                }
                current_arg.push(ch);
                has_arg = true;
            }
        }
    }

    if backslashes > 0 {
        current_arg.extend(std::iter::repeat_n('\\', backslashes));
    }
    if has_arg {
        args.push(current_arg);
    }

    args
}

/// Quote a single argument according to Windows `CommandLineToArgvW` rules so
/// it survives both `parse_command_line` and Win32 process creation unchanged.
#[must_use]
pub fn quote_argument(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '\r', '\n', '"']) {
        return arg.to_string();
    }

    let mut quoted = String::with_capacity(arg.len() + 2);
    quoted.push('"');
    let mut backslashes = 0usize;

    for ch in arg.chars() {
        match ch {
            '\\' => {
                backslashes += 1;
            }
            '"' => {
                quoted.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                quoted.push('"');
                backslashes = 0;
            }
            _ => {
                if backslashes > 0 {
                    quoted.extend(std::iter::repeat_n('\\', backslashes));
                    backslashes = 0;
                }
                quoted.push(ch);
            }
        }
    }

    if backslashes > 0 {
        quoted.extend(std::iter::repeat_n('\\', backslashes * 2));
    }
    quoted.push('"');
    quoted
}

/// Join arguments into a single command line, quoting where necessary.
#[must_use]
pub fn join_arguments<S: AsRef<str>>(arguments: &[S]) -> String {
    arguments
        .iter()
        .map(|arg| quote_argument(arg.as_ref()))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Extract the executable path (`argv[0]`) from a service `lpBinaryPathName`.
#[must_use]
pub fn extract_executable_path(command_line: &str) -> Option<String> {
    let trimmed = command_line.trim_start();
    if trimmed.is_empty() {
        return None;
    }

    if let Some(rest) = trimmed.strip_prefix('"') {
        let end = rest.find('"').unwrap_or(rest.len());
        Some(rest[..end].to_string())
    } else {
        let end = trimmed.find([' ', '\t']).unwrap_or(trimmed.len());
        Some(trimmed[..end].to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_simple_arguments() {
        assert_eq!(parse_command_line("a b c"), vec!["a", "b", "c"]);
    }

    #[test]
    fn parse_collapses_whitespace() {
        assert_eq!(parse_command_line("  a \t b  "), vec!["a", "b"]);
    }

    #[test]
    fn parse_quoted_argument_with_spaces() {
        assert_eq!(
            parse_command_line("\"a b\" c"),
            vec!["a b".to_string(), "c".to_string()]
        );
    }

    #[test]
    fn parse_preserves_empty_quoted_argument() {
        assert_eq!(parse_command_line("a \"\" b"), vec!["a", "", "b"]);
    }

    #[test]
    fn parse_escaped_quote() {
        assert_eq!(
            parse_command_line(r#"say \"hi\""#),
            vec!["say".to_string(), "\"hi\"".to_string()]
        );
    }

    #[test]
    fn parse_adjacent_quoted_segments() {
        assert_eq!(parse_command_line("\"a \"\"b\""), vec!["a b"]);
    }

    #[test]
    fn parse_hyphen_arguments() {
        assert_eq!(
            parse_command_line("--port 80 -v"),
            vec!["--port", "80", "-v"]
        );
    }

    #[test]
    fn quote_plain_argument_unchanged() {
        assert_eq!(quote_argument("abc"), "abc");
        assert_eq!(quote_argument(r"C:\Tools\Clash\"), r"C:\Tools\Clash\");
    }

    #[test]
    fn quote_argument_with_space() {
        assert_eq!(quote_argument("a b"), "\"a b\"");
    }

    #[test]
    fn quote_empty_argument() {
        assert_eq!(quote_argument(""), "\"\"");
    }

    #[test]
    fn quote_argument_with_quote() {
        assert_eq!(quote_argument("a\"b"), "\"a\\\"b\"");
    }

    #[test]
    fn quote_argument_with_trailing_backslash_and_space() {
        assert_eq!(
            quote_argument(r"C:\Program Files\"),
            r#""C:\Program Files\\""#
        );
    }

    #[test]
    fn trailing_backslash_does_not_swallow_following_arguments() {
        let original = vec![
            r"C:\Program Files\",
            "--port",
            "8080",
            r"D:\My Data\\",
            r#"val\"with\"quotes\"#,
        ];
        let joined = join_arguments(&original);
        assert_eq!(parse_command_line(&joined), original);
    }

    #[test]
    fn join_and_parse_round_trip() {
        let original = vec![
            "C:\\Program Files\\app.exe",
            "--name",
            "hello world",
            "",
            "x\"y",
            "trailing\\",
            "space and trailing\\",
            "multi\\\\\\",
            "quote\\\"and\\\\\"slash",
        ];
        let joined = join_arguments(&original);
        assert_eq!(parse_command_line(&joined), original);
    }

    #[test]
    fn extract_executable_handles_quoted_and_unquoted_paths() {
        assert_eq!(
            extract_executable_path(r#""C:\Program Files\nssm-rs\nssm-rs.exe" run MySvc"#),
            Some(r"C:\Program Files\nssm-rs\nssm-rs.exe".to_string())
        );
        assert_eq!(
            extract_executable_path(r"C:\Tools\nssm-rs.exe run MySvc"),
            Some(r"C:\Tools\nssm-rs.exe".to_string())
        );
        assert_eq!(extract_executable_path("   "), None);
    }
}
