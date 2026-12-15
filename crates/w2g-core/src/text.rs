//! Text collation helpers.

/// Collation key for Vietnamese-aware alphabetical ordering.
///
/// Groups letters by Vietnamese alphabet position (`a ă â b ...`) and folds tone
/// marks onto their base letter; callers keep a stable sort for tied keys.
/// Expects precomposed (NFC) input: decomposed combining marks are not normalized.
#[must_use]
pub fn vietnamese_sort_key(text: &str) -> String {
    const GROUPS: &[(&str, &str)] = &[
        ("aàáảãạ", "a0"),
        ("ăằắẳẵặ", "a1"),
        ("âầấẩẫậ", "a2"),
        ("b", "b"),
        ("c", "c"),
        ("d", "d0"),
        ("đ", "d1"),
        ("eèéẻẽẹ", "e0"),
        ("êềếểễệ", "e1"),
        ("g", "g"),
        ("h", "h"),
        ("iìíỉĩị", "i"),
        ("k", "k"),
        ("l", "l"),
        ("m", "m"),
        ("n", "n"),
        ("oòóỏõọ", "o0"),
        ("ôồốổỗộ", "o1"),
        ("ơờớởỡợ", "o2"),
        ("p", "p"),
        ("q", "q"),
        ("r", "r"),
        ("s", "s"),
        ("t", "t"),
        ("uùúủũụ", "u0"),
        ("ưừứửữự", "u1"),
        ("v", "v"),
        ("x", "x"),
        ("yỳýỷỹỵ", "y"),
    ];

    let mut key = String::with_capacity(text.len() * 2);
    for ch in text.chars() {
        let lower = ch.to_lowercase().next().unwrap_or(ch);
        if let Some((_, weight)) = GROUPS.iter().find(|(chars, _)| chars.contains(lower)) {
            key.push_str(weight);
        } else {
            key.push(lower);
        }
    }
    key
}

/// Case- and diacritic-insensitive key for Vietnamese text matching.
///
/// Folds tone marks and `đ`/`Đ` onto their ASCII base letters so a query typed
/// without diacritics matches accented text (and the reverse). Combining marks
/// (NFD input) are dropped, and non-Vietnamese characters are only lowercased.
#[must_use]
pub fn vietnamese_fold(text: &str) -> String {
    const ACCENTED: &[(char, &str)] = &[
        ('a', "àáảãạăằắẳẵặâầấẩẫậ"),
        ('d', "đ"),
        ('e', "èéẻẽẹêềếểễệ"),
        ('i', "ìíỉĩị"),
        ('o', "òóỏõọôồốổỗộơờớởỡợ"),
        ('u', "ùúủũụưừứửữự"),
        ('y', "ỳýỷỹỵ"),
    ];
    text.chars()
        .filter_map(|ch| {
            let lower = ch.to_lowercase().next().unwrap_or(ch);
            if lower.is_ascii() {
                return Some(lower);
            }
            if ('\u{300}'..='\u{36f}').contains(&lower) {
                return None;
            }
            Some(
                ACCENTED
                    .iter()
                    .find_map(|(base, marks)| marks.contains(lower).then_some(*base))
                    .unwrap_or(lower),
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sorted(words: &[&str]) -> Vec<String> {
        let mut out: Vec<String> = words.iter().map(|w| (*w).to_owned()).collect();
        out.sort_by_key(|w| vietnamese_sort_key(w));
        out
    }

    #[test]
    fn orders_vietnamese_letters_by_alphabet() {
        assert_eq!(
            sorted(&["Đà", "Dương", "Ân", "Ăn", "An", "Ba"]),
            ["An", "Ăn", "Ân", "Ba", "Dương", "Đà"]
        );
        assert_eq!(sorted(&["Ứng", "Uy", "Ưu", "Ổn", "Oanh", "Ơn"]), {
            ["Oanh", "Ổn", "Ơn", "Uy", "Ứng", "Ưu"]
        });
        assert_eq!(sorted(&["Ê", "Em", "E"]), ["E", "Em", "Ê"]);
    }

    #[test]
    fn folds_case_and_tone_marks() {
        assert_eq!(vietnamese_sort_key("Ấn"), vietnamese_sort_key("ân"));
        assert_eq!(vietnamese_sort_key("Đ"), vietnamese_sort_key("đ"));
    }

    #[test]
    fn folds_vietnamese_for_diacritic_insensitive_search() {
        assert_eq!(vietnamese_fold("Điện Ảnh Hà Nội"), "dien anh ha noi");
        assert_eq!(vietnamese_fold("Ảnh Đà Lạt"), vietnamese_fold("anh da lat"));
        assert_eq!(vietnamese_fold("示例艺人"), "示例艺人");
    }

    #[test]
    fn folds_every_vietnamese_vowel_family() {
        assert_eq!(vietnamese_fold("ăâêôơưđ"), "aaeooud");
        assert_eq!(vietnamese_fold("ĂÂÊÔƠƯĐ"), "aaeooud");
        assert_eq!(vietnamese_fold("ắẵặằ"), "aaaa");
    }

    #[test]
    fn folds_decomposed_combining_marks() {
        // NFD "ảnh" is a + hook above + n + h.
        assert_eq!(vietnamese_fold("a\u{309}nh"), "anh");
    }
}
