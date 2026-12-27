//! Fast lookup of the line and column of a byte offset.

/// Byte offsets of the line starts of a text, so that a lookup doesn't have to
/// scan the text from the beginning.
#[derive(Debug)]
pub struct LineIndex<'a> {
    source: &'a str,
    line_starts: Vec<usize>,
}

impl<'a> LineIndex<'a> {
    pub fn new(source: &'a str) -> Self {
        let line_starts = std::iter::once(0)
            .chain(source.match_indices('\n').map(|(i, _)| i + 1))
            .collect();
        Self {
            source,
            line_starts,
        }
    }

    /// The 0-based line `offset` is on. An offset past the end is on the last line.
    pub fn line(&self, offset: usize) -> usize {
        // The first line starts at 0, so at least one start is `<= offset`.
        self.line_starts.partition_point(|&start| start <= offset) - 1
    }

    /// The 0-based line and column of `offset`. Editors, ESLint and Svelte count
    /// columns in UTF-16 code units.
    pub fn line_column(&self, offset: usize) -> (usize, usize) {
        let line = self.line(offset);
        let start = self.line_starts[line];
        let column = self.source[start..]
            .char_indices()
            .take_while(|(i, _)| start + i < offset)
            .map(|(_, ch)| ch.len_utf16())
            .sum();
        (line, column)
    }
}

#[cfg(test)]
mod tests {
    use super::LineIndex;

    #[test]
    fn finds_lines_and_utf16_columns() {
        let index = LineIndex::new("ab\n💥c\r\n\nd");
        assert_eq!(index.line_column(0), (0, 0));
        assert_eq!(index.line_column(2), (0, 2), "the newline ends its line");
        assert_eq!(index.line_column(3), (1, 0));
        assert_eq!(index.line_column(7), (1, 2), "💥 is two UTF-16 units");
        assert_eq!(index.line_column(10), (2, 0));
        assert_eq!(index.line_column(11), (3, 0));
        assert_eq!(index.line_column(99), (3, 1), "past the end");
    }

    #[test]
    fn empty_text_has_one_line() {
        assert_eq!(LineIndex::new("").line_column(0), (0, 0));
    }
}
