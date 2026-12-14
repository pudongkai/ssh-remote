//! Line endings: Windows clipboard text uses CRLF, the wire format uses LF.

/// Converts CRLF line endings to LF. Lone CRs are kept.
pub fn crlf_to_lf(text: &str) -> String {
    text.replace("\r\n", "\n")
}

/// Converts LF line endings to CRLF without doubling existing CRLFs.
pub fn lf_to_crlf(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + text.len() / 16);
    let mut previous = '\0';
    for c in text.chars() {
        if c == '\n' && previous != '\r' {
            out.push('\r');
        }
        out.push(c);
        previous = c;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crlf_becomes_lf() {
        assert_eq!(crlf_to_lf("a\r\nb\r\n"), "a\nb\n");
        assert_eq!(crlf_to_lf("中文\r\n\r\nx"), "中文\n\nx");
        assert_eq!(crlf_to_lf("lone\rcr\n"), "lone\rcr\n");
    }

    #[test]
    fn lf_becomes_crlf_once() {
        assert_eq!(lf_to_crlf("a\nb\n"), "a\r\nb\r\n");
        assert_eq!(lf_to_crlf("\n\n中"), "\r\n\r\n中");
        assert_eq!(lf_to_crlf("already\r\nok"), "already\r\nok");
        assert_eq!(lf_to_crlf("lone\rcr"), "lone\rcr");
    }

    #[test]
    fn round_trip() {
        let text = "line 1\nline 2\n\n第三行";
        assert_eq!(crlf_to_lf(&lf_to_crlf(text)), text);
    }
}
