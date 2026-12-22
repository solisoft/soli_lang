/// The body of each `#{…}` in a string or query token, with its byte offset in
/// that token's text. Braces nest, so `#{ {"a": 1}["a"] }` is one body.
pub(crate) fn interpolation_bodies(raw: &str) -> Vec<(usize, &str)> {
    let bytes = raw.as_bytes();
    let mut bodies = Vec::new();
    let mut i = 0;
    while i + 1 < bytes.len() {
        if bytes[i] != b'#' || bytes[i + 1] != b'{' {
            i += 1;
            continue;
        }
        let body_start = i + 2;
        let mut depth = 1;
        let mut j = body_start;
        while j < bytes.len() && depth > 0 {
            match bytes[j] {
                b'{' => depth += 1,
                b'}' => depth -= 1,
                _ => {}
            }
            j += 1;
        }
        if depth != 0 {
            break;
        }
        bodies.push((body_start, &raw[body_start..j - 1]));
        i = j;
    }
    bodies
}
