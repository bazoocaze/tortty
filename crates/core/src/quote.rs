//! A path as the shell of the child has to see it.
//!
//! The rule lives here, and not in `crates/app/src/platform/`, for one reason:
//! `platform/windows.rs` only compiles on Windows, so a rule written there is a
//! rule nobody tests on the machine it is written on. Both dialects are pure
//! string work — no syscall, no window — and the platform module picks the one
//! its shell speaks.
//!
//! What a dropped file becomes is one of these strings, written into the child's
//! pty as if it had been typed. A quoting rule that is wrong does not fail: it
//! silently runs something else, which is why the awkward characters are the
//! ones with a case of their own here.

/// A POSIX shell's word: the path as typed at `bash`, `zsh`, `sh`...
///
/// A path made only of characters the shell does not touch goes out as it is
/// (the common case, readable); everything else is wrapped in single quotes with
/// the embedded `'` closed and escaped (`'\''`), the one form that survives `$`,
/// spaces, quotes and newlines without a second interpretation.
#[must_use]
pub fn posix(path: &str) -> String {
    fn safe(c: char) -> bool {
        c.is_ascii_alphanumeric() || "/._-+=@,:".contains(c)
    }
    if !path.is_empty() && path.chars().all(safe) {
        return path.to_string();
    }
    let mut out = String::with_capacity(path.len() + 2);
    out.push('\'');
    for c in path.chars() {
        if c == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(c);
        }
    }
    out.push('\'');
    out
}

/// A `cmd.exe` word: the path as typed at a `cmd` prompt, or why it cannot be.
///
/// Double quotes are the whole defence: inside them `cmd` takes `&`, `|`, `<`,
/// `>`, `^`, `(` and `)` literally, and the trailing-backslash rule keeps the
/// closing quote from being escaped when the command line reaches
/// `CreateProcess`. `%` is the exception and it is not a bug here: `cmd` expands
/// `%name%` and there is no escape for it at the prompt (`^%` is a literal
/// `^%`), so a path carrying two `%` has no answer — the caller refuses it
/// instead of typing something the shell will rewrite. `!` is the same story
/// under `setlocal enabledelayedexpansion`, which a prompt does not have.
pub fn cmd(path: &str) -> Result<String, &'static str> {
    // `(` and `)` are metacharacters to `cmd` and are deliberately absent
    fn safe(c: char) -> bool {
        c.is_ascii_alphanumeric() || "\\/._-+=@,:".contains(c)
    }
    // `%1` alone is not an expansion; `%name%` is, and a pair is the cheapest
    // honest test: it is the shape of every expansion there is
    if path.matches('%').count() >= 2 {
        return Err("cmd expands %name% and there is no escape for it");
    }
    if !path.is_empty() && path.chars().all(safe) {
        return Ok(path.to_string());
    }
    let mut out = String::with_capacity(path.len() + 2);
    out.push('"');
    for c in path.chars() {
        match c {
            '"' => out.push_str("\\\""),
            _ => out.push(c),
        }
    }
    // a run of trailing backslashes would escape the closing quote, and the
    // parser of the command line halves the run: each one needs a partner of its
    // own, so `C:\a\\` comes out with four
    let run = path.chars().rev().take_while(|c| *c == '\\').count();
    for _ in 0..run {
        out.push('\\');
    }
    out.push('"');
    Ok(out)
}

#[cfg(test)]
mod checks_quote {
    use super::{cmd, posix};

    /// The POSIX form, case by case: the shell does not touch a plain path, and
    /// everything else survives one level of parsing.
    #[test]
    fn a_posix_word_is_quoted_by_the_shells_rule() {
        assert_eq!(posix("/tmp/a.txt"), "/tmp/a.txt");
        assert_eq!(posix("/home/user/x-1_2.tar.gz"), "/home/user/x-1_2.tar.gz");
        assert_eq!(posix("/tmp/a b.txt"), "'/tmp/a b.txt'");
        assert_eq!(posix("/tmp/$HOME"), "'/tmp/$HOME'");
        assert_eq!(posix("/tmp/it's"), "'/tmp/it'\\''s'");
        assert_eq!(posix("/tmp/a\nb"), "'/tmp/a\nb'");
        // an empty path is still a word: two quotes, or the shell eats the next
        // argument
        assert_eq!(posix(""), "''");
    }

    /// The `cmd` form: what `cmd.exe` parses without help, what it needs quotes
    /// for, and the one character it will not give up.
    #[test]
    fn a_cmd_word_is_quoted_by_the_prompt_rule() {
        // nothing to do: the characters `cmd` passes through
        assert_eq!(
            cmd(r"C:\Users\me\a.txt").as_deref(),
            Ok(r"C:\Users\me\a.txt")
        );
        // a space, an `&` and a `^` are all inside the quotes, where `cmd` reads
        // them literally
        assert_eq!(
            cmd(r"C:\Program Files\a.txt").as_deref(),
            Ok(r#""C:\Program Files\a.txt""#)
        );
        assert_eq!(cmd(r"C:\tmp\a&b.txt").as_deref(), Ok(r#""C:\tmp\a&b.txt""#));
        assert_eq!(cmd(r"C:\tmp\a^b.txt").as_deref(), Ok(r#""C:\tmp\a^b.txt""#));
        // parentheses are metacharacters and must never leave bare: this path is
        // made of "safe" characters except for them
        assert_eq!(
            cmd(r"C:\tmp\a(1).txt").as_deref(),
            Ok(r#""C:\tmp\a(1).txt""#)
        );
        // a trailing backslash is doubled **inside the quotes**, or it escapes
        // the closing one; a bare word needs nothing, there is no quote to eat
        assert_eq!(cmd(r"C:\tmp\dir\").as_deref(), Ok(r"C:\tmp\dir\"));
        assert_eq!(
            cmd(r"C:\tmp\my dir\").as_deref(),
            Ok(r#""C:\tmp\my dir\\""#)
        );
        // and the whole run is doubled, not just the last one: the command line
        // halves what it reads before the closing quote
        assert_eq!(
            cmd(r"C:\tmp\my dir\\").as_deref(),
            Ok(r#""C:\tmp\my dir\\\\""#)
        );
        assert_eq!(
            cmd(r"C:\tmp\my dir\\\").as_deref(),
            Ok(r#""C:\tmp\my dir\\\\\\""#)
        );
        // one `%` is a literal; a pair is an expansion, and the caller refuses
        assert_eq!(cmd(r"C:\tmp\50%.txt").as_deref(), Ok(r#""C:\tmp\50%.txt""#));
        assert!(cmd(r"C:\tmp\%PATH%.txt").is_err());
    }
}
