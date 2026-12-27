//! `svelte/no-trailing-spaces` — disallow trailing whitespace at the end of lines.
//! 🔧 Fixable (Extension Rule)

use crate::line_index::LineIndex;
use crate::linter::{Fix, LintContext, Rule};
use oxc::span::Span;
use std::collections::HashSet;

pub struct NoTrailingSpaces;

impl Rule for NoTrailingSpaces {
    fn name(&self) -> &'static str {
        "svelte/no-trailing-spaces"
    }

    fn is_fixable(&self) -> bool {
        true
    }

    fn run<'a>(&self, ctx: &mut LintContext<'a>) {
        let opts = ctx
            .config
            .options
            .as_ref()
            .and_then(|v| v.as_array())
            .and_then(|arr| arr.first());

        let skip_blank_lines = opts
            .and_then(|o| o.get("skipBlankLines"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        let ignore_comments = opts
            .and_then(|o| o.get("ignoreComments"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        let source = ctx.source;

        let mut ignored_lines: HashSet<usize> = HashSet::new();

        collect_ignored_lines(source, ignore_comments, &mut ignored_lines);

        let mut next_line_start = 0;
        for (line_idx, full_line) in source.split_inclusive('\n').enumerate() {
            let line_start = next_line_start;
            next_line_start += full_line.len();

            let line = full_line.trim_end_matches(['\r', '\n']);
            let trimmed = line.trim_end();
            if trimmed.len() == line.len()
                || (skip_blank_lines && trimmed.is_empty())
                || ignored_lines.contains(&line_idx)
            {
                continue;
            }
            let span = Span::new(
                (line_start + trimmed.len()) as u32,
                (line_start + line.len()) as u32,
            );
            ctx.diagnostic_with_fix(
                "Trailing spaces not allowed.",
                span,
                Fix {
                    span,
                    replacement: String::new(),
                },
            );
        }
    }
}

fn collect_ignored_lines(source: &str, ignore_comments: bool, ignored: &mut HashSet<usize>) {
    let lines = LineIndex::new(source);
    let bytes = source.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    while i < len {
        if bytes[i] == b'\'' || bytes[i] == b'"' {
            let q = bytes[i];
            i += 1;
            while i < len && bytes[i] != q {
                if bytes[i] == b'\\' {
                    i += 1;
                }
                i += 1;
            }
            i += 1;
            continue;
        }
        if i + 3 < len
            && bytes[i] == b'<'
            && bytes[i + 1] == b'!'
            && bytes[i + 2] == b'-'
            && bytes[i + 3] == b'-'
        {
            let start_pos = i;
            i += 4;
            while i + 2 < len && !(bytes[i] == b'-' && bytes[i + 1] == b'-' && bytes[i + 2] == b'>')
            {
                i += 1;
            }
            let end_pos = if i + 2 < len { i + 3 } else { len };
            i = end_pos;
            if ignore_comments {
                let sl = lines.line(start_pos);
                let el = lines.line(end_pos.saturating_sub(1));
                for ln in sl..el {
                    ignored.insert(ln);
                }
            }
            continue;
        }
        if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            let start_pos = i;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            if ignore_comments {
                ignored.insert(lines.line(start_pos));
            }
            continue;
        }
        if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            let start_pos = i;
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i += 2;
            if ignore_comments {
                let sl = lines.line(start_pos);
                let el = lines.line(i.saturating_sub(1));
                for ln in sl..el {
                    ignored.insert(ln);
                }
            }
            continue;
        }
        if bytes[i] == b'`' {
            let open_pos = i;
            i += 1;
            let mut depth = 0usize;
            while i < len {
                if bytes[i] == b'\\' {
                    i += 2;
                    continue;
                }
                if bytes[i] == b'$' && i + 1 < len && bytes[i + 1] == b'{' {
                    depth += 1;
                    i += 2;
                    continue;
                }
                if depth > 0 && bytes[i] == b'}' {
                    depth -= 1;
                    i += 1;
                    continue;
                }
                if depth == 0 && bytes[i] == b'`' {
                    break;
                }
                i += 1;
            }
            let close_pos = i;
            i += 1;
            let ol = lines.line(open_pos);
            let cl = lines.line(close_pos);
            if cl > ol {
                for ln in ol..cl {
                    ignored.insert(ln);
                }
            }
            continue;
        }
        i += 1;
    }
}
