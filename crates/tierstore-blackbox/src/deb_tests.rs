//! The rewrite of a Debian package's `data.tar.zst`: the members and bytes of what it writes, and
//! every package it refuses, by its message.

use std::io::Cursor;

use ruzstd::encoding::{CompressionLevel, compress_to_vec};
use tierstore_testkit::dir::TestDir;

use super::*;

/// The header of a member named `name` with `len` bytes, dated, owned and moded as dpkg-deb
/// writes them.
fn header(name: &str, len: usize) -> Vec<u8> {
    format!(
        "{name:<16}{:<12}{:<6}{:<6}{:<8}{len:<10}`\n",
        1_706_684_940, 0, 0, 100_644
    )
    .into_bytes()
}

/// An ar archive of `members`, each padded to an even offset.
fn ar(members: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    for (name, bytes) in members {
        out.extend(header(name, bytes.len()));
        out.extend(*bytes);
        if bytes.len() % 2 == 1 {
            out.push(b'\n');
        }
    }
    out
}

fn zstd(bytes: &[u8]) -> Vec<u8> {
    compress_to_vec(bytes, CompressionLevel::Fastest)
}

/// What [`rewrite`] writes for `input`, or its message.
fn rewritten(input: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Cursor::new(Vec::new());
    rewrite(&mut Cursor::new(input), &mut out).map_err(|e| e.to_string())?;
    Ok(out.into_inner())
}

/// A tar-like payload of `len` bytes that is not one byte repeated.
fn payload(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i * 7 % 251) as u8).collect()
}

/// Asserts that a package of Ubuntu's shape (`debian-binary`, `control.tar.zst`, `data.tar.zst`)
/// comes out as the same archive with `data.tar` in the third place: the other members byte for
/// byte, the data member decompressed under the zstd member's date, owner and mode.
#[test]
fn the_data_member_is_decompressed_in_its_place_and_the_rest_copied() {
    let control = zstd(b"control files");
    let data = payload(10_000);
    let input = ar(&[
        ("debian-binary", b"2.0\n"),
        ("control.tar.zst", &control),
        ("data.tar.zst", &zstd(&data)),
    ]);
    let want = ar(&[
        ("debian-binary", b"2.0\n"),
        ("control.tar.zst", &control),
        ("data.tar", &data),
    ]);
    assert_eq!(rewritten(&input).unwrap(), want);
}

/// Asserts that a data member of several frames, one after another, is every frame's bytes in
/// order.
#[test]
fn every_frame_of_the_data_member_is_decompressed_in_order() {
    let (first, second) = (payload(3_000), b"the second frame".to_vec());
    let mut frames = zstd(&first);
    frames.extend(zstd(&second));
    let input = ar(&[("debian-binary", b"2.0\n"), ("data.tar.zst", &frames)]);
    let want = ar(&[
        ("debian-binary", b"2.0\n"),
        ("data.tar", &[first, second].concat()),
    ]);
    assert_eq!(rewritten(&input).unwrap(), want);
}

/// Asserts the padding of odd members: an odd member copied keeps its newline, an odd compressed
/// member's newline is not read as the next header, and an odd decompressed member gets one; an
/// even one, none; and an empty data member comes out as an empty `data.tar`.
#[test]
fn odd_members_are_padded_in_the_input_and_the_output() {
    for len in [0, 1, 2, 1_001] {
        let data = payload(len);
        let packed = zstd(&data);
        let input = ar(&[("odd", b"abc"), ("data.tar.zst", &packed), ("after", b"x")]);
        let want = ar(&[("odd", b"abc"), ("data.tar", &data), ("after", b"x")]);
        assert_eq!(
            rewritten(&input).unwrap(),
            want,
            "a data.tar of {len} bytes"
        );
    }
    // One member odd compressed and even plain, and one the other way round, so each side's
    // padding is decided by its own size.
    for (packed_odd, plain_odd) in [(true, false), (false, true)] {
        let data = (1..256)
            .map(payload)
            .find(|d| {
                zstd(d).len() % 2 == usize::from(packed_odd)
                    && d.len() % 2 == usize::from(plain_odd)
            })
            .unwrap();
        let input = ar(&[("data.tar.zst", &zstd(&data)), ("after", b"xy")]);
        let want = ar(&[("data.tar", &data), ("after", b"xy")]);
        assert_eq!(
            rewritten(&input).unwrap(),
            want,
            "{} bytes from {}",
            data.len(),
            zstd(&data).len()
        );
    }
}

/// Asserts that an empty `data.tar.zst` member (no frame at all) comes out as an empty `data.tar`.
#[test]
fn an_empty_data_member_is_an_empty_data_tar() {
    let input = ar(&[("debian-binary", b"2.0\n"), ("data.tar.zst", b"")]);
    let want = ar(&[("debian-binary", b"2.0\n"), ("data.tar", b"")]);
    assert_eq!(rewritten(&input).unwrap(), want);
}

/// A seekable output that refuses every write once it holds `room` bytes.
struct Full {
    out: Cursor<Vec<u8>>,
    room: u64,
}

impl Write for Full {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.out.position() >= self.room {
            return Err(io::Error::new(
                io::ErrorKind::StorageFull,
                "the output is full",
            ));
        }
        let n = buf.len().min((self.room - self.out.position()) as usize);
        self.out.write(&buf[..n])
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Seek for Full {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.out.seek(to)
    }
}

/// Asserts that an output that fills up is named as a failed write, wherever it fills: in the
/// magic, a copied member's header or bytes, the data member's header or its decompressed bytes,
/// or a padding byte; never as a zstd failure.
#[test]
fn an_output_that_fills_up_is_a_failed_write_not_a_zstd_one() {
    let data = payload(5_000);
    let input = ar(&[("odd", b"abc"), ("data.tar.zst", &zstd(&data))]);
    let whole = rewritten(&input).unwrap().len() as u64;
    let points = [
        0,
        4,
        8 + 30,
        8 + 60 + 1,
        8 + 60 + 3,
        8 + 64 + 30,
        8 + 64 + 60 + 100,
        whole - 1,
    ];
    for room in points {
        let mut out = Full {
            out: Cursor::new(Vec::new()),
            room,
        };
        let why = rewrite(&mut Cursor::new(&input), &mut out)
            .unwrap_err()
            .to_string();
        assert_eq!(why, "the output is full", "room for {room} bytes");
    }
}

/// Asserts that a member name written with GNU ar's closing `/` is read as the name.
#[test]
fn a_member_name_closed_with_a_slash_is_the_name() {
    let data = payload(100);
    let input = ar(&[("data.tar.zst/", &zstd(&data))]);
    assert_eq!(rewritten(&input).unwrap(), ar(&[("data.tar", &data)]));
}

/// Asserts each package that is refused, by its whole message.
#[test]
fn a_package_that_is_not_one_this_rewrites_is_named_with_why() {
    let good = zstd(&payload(500));
    let whole = ar(&[("debian-binary", b"2.0\n"), ("data.tar.zst", &good)]);
    let cases: Vec<(&str, Vec<u8>, &str)> = vec![
        (
            "empty",
            Vec::new(),
            "it is not an ar archive (a .deb starts with `!<arch>`)",
        ),
        (
            "not ar",
            b"PK\x03\x04 a zip file".to_vec(),
            "it is not an ar archive (a .deb starts with `!<arch>`)",
        ),
        (
            "no member",
            MAGIC.to_vec(),
            "it has no `data.tar.zst` (its members: )",
        ),
        (
            "already plain",
            ar(&[
                ("debian-binary", b"2.0\n"),
                ("control.tar.zst", b"c"),
                ("data.tar.xz", b"x"),
            ]),
            "it has no `data.tar.zst` (its members: debian-binary, control.tar.zst, data.tar.xz)",
        ),
        (
            "cut header",
            whole[..MAGIC.len() + 30].to_vec(),
            "it ends inside a member's header",
        ),
        (
            "header end",
            [&MAGIC[..], &header("a", 0)[..HEADER - 2], b"!\n"].concat(),
            "a member's header does not end as an ar header ends",
        ),
        (
            "size",
            [
                &MAGIC[..],
                &header("debian-binary", 0)[..SIZE_AT],
                b"4x        `\n",
            ]
            .concat(),
            "the size of member `debian-binary` is not a number",
        ),
        (
            "size not text",
            [&MAGIC[..], &header("a", 0)[..SIZE_AT], b"\xff         `\n"].concat(),
            "the size of member `a` is not a number",
        ),
        (
            "cut member",
            ar(&[("debian-binary", b"2.0\n")])[..MAGIC.len() + HEADER + 2].to_vec(),
            "it ends inside member `debian-binary`",
        ),
        (
            "cut padding",
            ar(&[("odd", b"abc")])[..MAGIC.len() + HEADER + 3].to_vec(),
            "it ends inside member `odd`",
        ),
    ];
    for (what, input, want) in cases {
        assert_eq!(rewritten(&input).unwrap_err(), want, "{what}");
    }
    // A data member zstd cannot decode is named so, and what zstd said follows (ruzstd's words).
    let zstd_cases: Vec<(&str, Vec<u8>)> = vec![
        ("cut data member", whole[..whole.len() - 10].to_vec()),
        ("not zstd", ar(&[("data.tar.zst", b"not a zstd frame")])),
        (
            "bytes after the frame",
            ar(&[("data.tar.zst", &[&good[..], b"tail"].concat())]),
        ),
    ];
    for (what, input) in zstd_cases {
        let why = rewritten(&input).unwrap_err();
        let said = why.strip_prefix("its `data.tar.zst` cannot be decompressed: ");
        assert!(said.is_some_and(|said| !said.is_empty()), "{what}: {why}");
    }
}

/// Asserts the size field: decimal padded to ten bytes, and a size of more than ten digits
/// refused by name.
#[test]
fn a_size_is_ten_bytes_of_decimal_or_refused() {
    assert_eq!(&size_field(0).unwrap(), b"0         ");
    assert_eq!(&size_field(9_999_999_999).unwrap(), b"9999999999");
    assert_eq!(
        size_field(10_000_000_000).unwrap_err().to_string(),
        "its `data.tar` would be 10000000000 bytes, more than an ar header can say"
    );
}

/// Asserts the program: a package rewritten into a new file with status 0 and nothing said; one
/// it refuses, an input that is not there and an output that is there already with status 1 and
/// the input named; and arguments that are not two paths with status 2 and the usage.
#[test]
fn the_program_writes_a_new_file_or_says_why_not() {
    let dir = TestDir::under(std::env::temp_dir(), "blackbox-deb-unzstd");
    let data = payload(2_000);
    let input = dir.path().join("in.deb");
    std::fs::write(
        &input,
        ar(&[("debian-binary", b"2.0\n"), ("data.tar.zst", &zstd(&data))]),
    )
    .unwrap();
    let run = |args: &[&Path]| {
        let mut err = Vec::new();
        let argv = std::iter::once(OsString::from(PROGRAM))
            .chain(args.iter().map(|p| p.as_os_str().to_owned()));
        let code = main(argv, &mut err);
        (code, String::from_utf8(err).unwrap())
    };

    let out = dir.path().join("out.deb");
    assert_eq!(run(&[&input, &out]), (0, String::new()));
    assert_eq!(
        std::fs::read(&out).unwrap(),
        ar(&[("debian-binary", b"2.0\n"), ("data.tar", &data)])
    );

    assert_eq!(
        run(&[&input, &out]),
        (
            1,
            format!(
                "{PROGRAM}: {}: File exists (os error 17)\n",
                input.display()
            )
        )
    );
    let missing = dir.path().join("missing.deb");
    assert_eq!(
        run(&[&missing, &dir.path().join("out2.deb")]),
        (
            1,
            format!(
                "{PROGRAM}: {}: No such file or directory (os error 2)\n",
                missing.display()
            )
        )
    );
    let plain = dir.path().join("plain.deb");
    std::fs::write(&plain, ar(&[("data.tar", b"tar")])).unwrap();
    assert_eq!(
        run(&[&plain, &dir.path().join("out3.deb")]),
        (
            1,
            format!(
                "{PROGRAM}: {}: it has no `data.tar.zst` (its members: data.tar)\n",
                plain.display()
            )
        )
    );

    let usage = (2, format!("usage: {PROGRAM} <in.deb> <out.deb>\n"));
    assert_eq!(run(&[]), usage);
    assert_eq!(run(&[&input]), usage);
    assert_eq!(run(&[&input, &out, &out]), usage);
}
