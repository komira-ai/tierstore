//! The bytes of the bench's objects and the check of a read against them.

use super::*;

/// Asserts that an object's bytes depend on its seed alone, that two keys give two objects, that
/// the bytes are not zeros, and that a length that is not a whole word is cut from the last word.
#[test]
fn an_object_is_the_same_for_the_same_key_and_another_for_another() {
    let (a, b) = (seed_of("cas/bench/a"), seed_of("cas/bench/b"));
    assert_ne!(a, b);
    assert_eq!(object(a, 1000), object(a, 1000));
    assert_ne!(object(a, 1000), object(b, 1000));
    assert_eq!(object(a, 1003)[..1000], object(a, 1000)[..]);
    assert_eq!(object(a, 0), Vec::<u8>::new());
    assert!(object(a, 1 << 16).iter().any(|byte| *byte != 0));
    assert_eq!(object(a, 20)[11], byte(a, 11));
}

/// Asserts that a piece that is the object's bytes at its offset is right, whatever its offset
/// and length (a word's start or not, shorter than a word or not), and that a wrong byte is
/// named by its offset in the head, in a whole word and in the tail of a piece, and a piece of no
/// byte is right.
#[test]
fn a_read_is_checked_against_its_object_at_any_offset() {
    let seed = seed_of("cas/bench/c");
    let whole = object(seed, 64);
    for offset in 0..16usize {
        for end in offset..40 {
            assert_eq!(first_wrong(seed, offset as u64, &whole[offset..end]), None);
        }
    }
    for wrong in [3usize, 9, 17, 30, 34] {
        let mut bad = whole.clone();
        bad[wrong] ^= 1;
        assert_eq!(first_wrong(seed, 3, &bad[3..35]), Some(wrong as u64));
        assert_eq!(first_wrong(seed, 0, &bad), Some(wrong as u64));
    }
    assert_eq!(first_wrong(seed, 5, &[]), None);
}
