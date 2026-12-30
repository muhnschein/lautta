// SPDX-License-Identifier: LGPL-2.1-or-later

use crate::num::At as _;
use crate::num::Num as _;
use std::fmt;
use std::sync::Arc;
use zeroize::Zeroizing;

struct Secret {
    text: Zeroizing<String>,
    sevenz: sevenz_rust2::Password,
}

#[derive(Clone)]
pub struct Password(Arc<Secret>);

impl PartialEq for Password {
    fn eq(&self, other: &Self) -> bool {
        self.0.text == other.0.text
    }
}

impl Eq for Password {}

impl Password {
    #[must_use]
    pub fn new(text: &str) -> Option<Self> {
        Self::from_text(text.to_owned())
    }

    #[must_use]
    pub fn from_text(text: String) -> Option<Self> {
        let text = Zeroizing::new(text);
        (!text.is_empty()).then(|| {
            let sevenz = text.as_str().into();
            Self(Arc::new(Secret { text, sevenz }))
        })
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0.text
    }

    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        self.0.text.as_bytes()
    }

    #[must_use]
    pub fn sevenz(&self) -> &sevenz_rust2::Password {
        &self.0.sevenz
    }
}

impl fmt::Debug for Password {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Password(..)")
    }
}

const WEIGH_CHARS: usize = 64;
const STRONG_BITS: f64 = 70.0;

fn alphabet(chars: &[char]) -> u32 {
    let has = |test: fn(&char) -> bool| chars.iter().any(test);
    let mut size = 0_u32;
    if has(char::is_ascii_lowercase) {
        size = size.saturating_add(26);
    }
    if has(char::is_ascii_uppercase) {
        size = size.saturating_add(26);
    }
    if has(char::is_ascii_digit) {
        size = size.saturating_add(10);
    }
    if has(|c| c.is_ascii_punctuation() || *c == ' ') {
        size = size.saturating_add(33);
    }
    if has(|c| !c.is_ascii()) {
        size = size.saturating_add(100);
    }
    size
}

fn fresh(chars: &[char]) -> usize {
    let follows = |before: char, c: char| {
        i64::from(u32::from(c))
            .saturating_sub(i64::from(u32::from(before)))
            .abs()
            <= 1
    };
    chars
        .windows(2)
        .filter(|w| !follows(w.at(0), w.at(1)))
        .count()
        .saturating_add(1)
}

#[must_use]
pub fn strength_bits(text: &str) -> f64 {
    let chars: Vec<char> = text.chars().take(WEIGH_CHARS).collect();
    if chars.is_empty() {
        return 0.0;
    }
    fresh(&chars).to_f64() * f64::from(alphabet(&chars).max(1)).log2()
}

#[must_use]
pub fn is_weak(text: &str) -> bool {
    !text.is_empty() && strength_bits(text) < STRONG_BITS
}

#[cfg(test)]
#[allow(clippy::float_cmp)]
mod tests {
    use super::*;

    #[test]
    fn empty_text_is_no_password() {
        assert!(Password::new("").is_none());
        assert_eq!(
            Password::new("pw").map(|p| p.as_bytes().to_vec()),
            Some(b"pw".to_vec())
        );
    }

    #[test]
    fn passwords_are_equal_by_their_text() {
        assert!(Password::new("pw") == Password::new("pw"));
        assert!(Password::new("pw") != Password::new("Pw"));
    }

    #[test]
    fn debug_hides_the_text() {
        let p = Password::new("hunter2").expect("password");
        assert_eq!(format!("{p:?}"), "Password(..)");
    }

    #[test]
    fn weak_and_strong_passwords() {
        assert!(is_weak("password"));
        assert!(is_weak("1234"));
        assert!(is_weak("summer2024"));
        assert!(!is_weak("correct horse battery staple"));
        assert!(!is_weak("Vq7#pL2!xZ9@"));
        assert!(!is_weak(""), "no password is not a weak one");
    }

    #[test]
    fn repeats_and_runs_add_nothing() {
        assert!(is_weak("Vq7#"));
        assert!(is_weak(&"x".repeat(64)));
        assert!(is_weak("abcdefghijklmnopqrstuvwxyz"));
        assert!(is_weak("zyxwvutsrqponmlkjihgfedcba"));
        assert!(is_weak("12345678901234567890"));
        assert_eq!(strength_bits("aaaa"), strength_bits("a"));
        assert_eq!(strength_bits("abcd"), strength_bits("a"));
        assert_eq!(strength_bits("dcba"), strength_bits("d"));
        assert_eq!(strength_bits("acac"), 4.0 * 26f64.log2());
    }

    #[test]
    fn each_kind_of_character_widens_the_alphabet() {
        assert_eq!(strength_bits("q"), 26f64.log2());
        assert_eq!(strength_bits("Q"), 26f64.log2());
        assert_eq!(strength_bits("7"), 10f64.log2());
        assert_eq!(strength_bits("#"), 33f64.log2());
        assert_eq!(strength_bits(" "), 33f64.log2());
        assert_eq!(strength_bits("ä"), 100f64.log2());
        assert_eq!(strength_bits("qQ7#ä"), 5.0 * 195f64.log2());
        assert_eq!(strength_bits(""), 0.0);
    }

    #[test]
    fn strong_starts_at_seventy_bits() {
        let lower_15 = "qwhtzmqwhtzmqwh";
        assert!(strength_bits(lower_15) >= STRONG_BITS);
        assert!(!is_weak(lower_15));
        let lower_14 = lower_15.get(..14).unwrap();
        assert!(strength_bits(lower_14) < STRONG_BITS);
        assert!(is_weak(lower_14));
        assert!(!is_weak("Vq7#pL2!xZ9"));
        assert!(is_weak("Vq7#pL2!xZ"));
        assert!(!is_weak("ääöüßéèêñçåøæœ"));
    }

    #[test]
    fn long_text_is_weighed_by_its_start() {
        let long = "Vq7#pL2!xZ9@".repeat(100);
        assert!(!is_weak(&long));
        let weak_start = format!("{}{}", "a".repeat(WEIGH_CHARS), "Vq7#pL2!xZ9@");
        assert!(is_weak(&weak_start));
    }
}
