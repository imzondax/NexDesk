// NexDesk, ZNDX Software

/// Finds the letters of `query` in `text` in order, ignoring case and spaces in the query.
/// Returns the positions (in characters) of the matches, or `None` when a letter is missing.
pub fn fuzzy(query: &str, text: &str) -> Option<Vec<usize>> {
    let same = |a: char, b: char| a.to_lowercase().eq(b.to_lowercase());
    let mut letters = query.chars().filter(|c| !c.is_whitespace()).peekable();
    let mut hits = Vec::new();
    for (position, letter) in text.chars().enumerate() {
        if letters.next_if(|&wanted| same(wanted, letter)).is_some() {
            hits.push(position);
        }
    }
    letters.peek().is_none().then_some(hits)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_letters_in_order() {
        assert_eq!(fuzzy("sv", "FS01 File server"), Some(vec![1, 13]));
        assert_eq!(fuzzy("SQ 1", "sql01"), Some(vec![0, 1, 4]));
        assert_eq!(fuzzy("ØK", "Blå økt"), Some(vec![4, 5]));
        assert_eq!(fuzzy("", "a"), Some(vec![]));
        assert_eq!(fuzzy("ba", "ab"), None);
    }
}
