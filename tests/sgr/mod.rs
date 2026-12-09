/// The parameters of each SGR sequence in `text`, in order: `1` for `ESC[1m`.
pub fn sgr_codes(text: &str) -> Vec<&str> {
    text.match_indices('\x1b')
        .filter_map(|(start, _)| {
            let length = sgr_length(&text[start..])?;
            Some(&text[start + 2..start + length - 1])
        })
        .collect()
}

/// The length of the SGR sequence (`ESC[<digits and ;>m`) that opens `text`, if one does.
pub fn sgr_length(text: &str) -> Option<usize> {
    let params = text.strip_prefix("\x1b[")?;
    let end = params.find(|c: char| !(c.is_ascii_digit() || c == ';'))?;
    params[end..].starts_with('m').then_some(end + 3)
}
