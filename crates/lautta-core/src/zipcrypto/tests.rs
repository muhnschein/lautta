// SPDX-License-Identifier: LGPL-2.1-or-later
#![allow(clippy::arithmetic_side_effects)]

use super::*;

fn pw(text: &str) -> Password {
    Password::new(text).unwrap()
}

pub(crate) fn encrypt(password: &[u8], check: u8, plain: &[u8]) -> Vec<u8> {
    let mut keys = Keys::new(password);
    let mut head = [0x5Au8; HEADER_LEN];
    head[head.len() - 1] = check;
    head.iter()
        .chain(plain)
        .map(|&p| {
            let t = (keys.0[2] | 2) & 0xFFFF;
            let c = p ^ ((t.wrapping_mul(t ^ 1) >> 8) & 0xFF) as u8;
            keys.update(p);
            c
        })
        .collect()
}

#[test]
fn what_encrypt_makes_decrypts_back() {
    let secret = encrypt(b"pw", 0xA7, b"plain text");
    let mut dec = Decryptor::new(&secret[..], &pw("pw"), 0xA7).unwrap();
    let mut out = Vec::new();
    dec.read_to_end(&mut out).unwrap();
    assert_eq!(out, b"plain text");
}

#[test]
fn crc_table_matches_crc32() {
    let data = b"The quick brown fox jumps over the lazy dog";
    let crc = !data.iter().fold(!0u32, |c, &b| crc_step(c, b));
    assert_eq!(crc, 0x414F_A339);
}

#[test]
fn a_short_header_is_an_error_not_a_panic() {
    assert!(Decryptor::new(&[0u8; 11][..], &pw("pw"), 0).is_err());
}

#[test]
fn only_the_password_whose_check_byte_matches_opens() {
    let head = [0u8; 12];
    let mut keys = Keys::new(b"pw");
    let check = head.iter().fold(0, |_, &b| keys.decrypt(b));
    Decryptor::new(&head[..], &pw("pw"), check).unwrap();
    assert_eq!(
        Decryptor::new(&head[..], &pw("pw"), check ^ 1)
            .err()
            .map(|e| e.kind),
        Some(ErrorKind::WrongPassword)
    );
}
