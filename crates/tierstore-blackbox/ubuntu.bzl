"""The packages of Ubuntu 24.04 that compile C in the farm's base image: what `apt-get install --no-install-recommends gcc make` adds to
the image's packages (`docker.io/library/ubuntu@sha256:f610ab94...`, noble-20260917), each pinned by its URL in Ubuntu's snapshot archive at
2026-09-17 (`https://snapshot.ubuntu.com/ubuntu/20260917T000000Z`, noble, noble-updates and noble-security: the snapshot whose libc6 is the
image's own, 2.39-0ubuntu8.9), its SHA-256 and its size. `make` and `gcc` 13 with what they run (cpp, the assembler of binutils, the
libraries of each); no headers and no linker's start files (libc6-dev is a recommendation of gcc's), since an example compiles each unit with
`-c` alone. Each was unpacked over the image with no maintainer script, and `gcc -O2 -c` and `make` then ran as an ordinary user; no two of
them ship one file, nor a file the image has. Ubuntu's packages have a `data.tar.zst` data member, which the black-box runner of the pinned
buildrules refuses (komira-ai/buildrules#267): `examples_linux_x86_64` cannot put them onto its image until the pin moves to a buildrules
that reads it. The one link their scripts make that a test needs, `cc`, is the driver's (`tierstore_examples::installed`). One line per
package, in name order."""

UBUNTU_NOBLE_C_COMPILER = [
    {"url": "https://snapshot.ubuntu.com/ubuntu/20260917T000000Z/pool/main/b/binutils/binutils_2.42-4ubuntu2.10_amd64.deb", "sha256": "b3b5a84181a38fd191820b2cdcc1a3eeb1cd6333ad472f2092f96e81047e9c74", "size": 18154},
    {"url": "https://snapshot.ubuntu.com/ubuntu/20260917T000000Z/pool/main/b/binutils/binutils-common_2.42-4ubuntu2.10_amd64.deb", "sha256": "d136073f5e2153f3df11c1d08d66727b9466b28ff483f50085f14bbe3464b5ee", "size": 240286},
    {"url": "https://snapshot.ubuntu.com/ubuntu/20260917T000000Z/pool/main/b/binutils/binutils-x86-64-linux-gnu_2.42-4ubuntu2.10_amd64.deb", "sha256": "1e510a15f30208d39edcd840e48f26a77bbca7c417805eeccb1e3f7de198ef29", "size": 2462744},
    {"url": "https://snapshot.ubuntu.com/ubuntu/20260917T000000Z/pool/main/g/gcc-defaults/cpp_13.2.0-7ubuntu1_amd64.deb", "sha256": "b51f8094760f7b41afdcb1fe1b5a57fc64b75a090859918af17450a10f8c7d31", "size": 22442},
    {"url": "https://snapshot.ubuntu.com/ubuntu/20260917T000000Z/pool/main/g/gcc-13/cpp-13_13.3.0-6ubuntu2%7e24.04.1_amd64.deb", "sha256": "c7535331fbb183c802c3bf4b6b210872dcc12d0421b3212b3c4b940f2c59ed3a", "size": 1042},
    {"url": "https://snapshot.ubuntu.com/ubuntu/20260917T000000Z/pool/main/g/gcc-13/cpp-13-x86-64-linux-gnu_13.3.0-6ubuntu2%7e24.04.1_amd64.deb", "sha256": "2ca48bf0c2d6465bc39322899715a85d934b4d7442dd5586a7bebbe3ce0f806b", "size": 10714542},
    {"url": "https://snapshot.ubuntu.com/ubuntu/20260917T000000Z/pool/main/g/gcc-defaults/cpp-x86-64-linux-gnu_13.2.0-7ubuntu1_amd64.deb", "sha256": "85059b30960de3582e8612740614da3dfe47241d0368a28dea686188cf7648dd", "size": 5326},
    {"url": "https://snapshot.ubuntu.com/ubuntu/20260917T000000Z/pool/main/g/gcc-defaults/gcc_13.2.0-7ubuntu1_amd64.deb", "sha256": "0e0bb8b25153ed1c44ab92bc219eed469fcb5820c5c0bc6454b2fd366a33d3ee", "size": 5018},
    {"url": "https://snapshot.ubuntu.com/ubuntu/20260917T000000Z/pool/main/g/gcc-13/gcc-13_13.3.0-6ubuntu2%7e24.04.1_amd64.deb", "sha256": "7438ff160b020a74970672189ecae25d0ca650de6d7f543f12a3134192cffbd9", "size": 494262},
    {"url": "https://snapshot.ubuntu.com/ubuntu/20260917T000000Z/pool/main/g/gcc-13/gcc-13-base_13.3.0-6ubuntu2%7e24.04.1_amd64.deb", "sha256": "e859aca26585bb91113a451f1e66bc0e5283cb08797d679aacc1d936ae6dff8e", "size": 51616},
    {"url": "https://snapshot.ubuntu.com/ubuntu/20260917T000000Z/pool/main/g/gcc-13/gcc-13-x86-64-linux-gnu_13.3.0-6ubuntu2%7e24.04.1_amd64.deb", "sha256": "a134b0319a82d14581b3a14820d2832af4ec9778ed8b9b4ddaeecfb0555ec325", "size": 21084546},
    {"url": "https://snapshot.ubuntu.com/ubuntu/20260917T000000Z/pool/main/g/gcc-defaults/gcc-x86-64-linux-gnu_13.2.0-7ubuntu1_amd64.deb", "sha256": "72e79089a10e381360bfc6f03c5e5d8c2ff177d6dbac2cd7ffb3cc1383f57591", "size": 1212},
    {"url": "https://snapshot.ubuntu.com/ubuntu/20260917T000000Z/pool/main/g/gcc-14/libasan8_14.2.0-4ubuntu2%7e24.04.1_amd64.deb", "sha256": "8321aac6230fa1da320e76eb6288b7436164624aec449ed3933ea6c4cc86daac", "size": 3026656},
    {"url": "https://snapshot.ubuntu.com/ubuntu/20260917T000000Z/pool/main/g/gcc-14/libatomic1_14.2.0-4ubuntu2%7e24.04.1_amd64.deb", "sha256": "fe49cbbc7be753528380c724a8eef5f1e31dffa9221f692c5069048d81c7449d", "size": 10466},
    {"url": "https://snapshot.ubuntu.com/ubuntu/20260917T000000Z/pool/main/b/binutils/libbinutils_2.42-4ubuntu2.10_amd64.deb", "sha256": "064dce00ce94e1fc2d33779cb0071088f4c8aac79e85345f2e78a020f7d14699", "size": 576834},
    {"url": "https://snapshot.ubuntu.com/ubuntu/20260917T000000Z/pool/main/g/gcc-14/libcc1-0_14.2.0-4ubuntu2%7e24.04.1_amd64.deb", "sha256": "454456436ca767817a860557263d7cc2489f0a410f03efff4c0bb236d579ec09", "size": 48002},
    {"url": "https://snapshot.ubuntu.com/ubuntu/20260917T000000Z/pool/main/b/binutils/libctf-nobfd0_2.42-4ubuntu2.10_amd64.deb", "sha256": "da352eb7fa6c4369d2a6c1e5e680f574eda2e38576563326b18d9e47e61c4078", "size": 98012},
    {"url": "https://snapshot.ubuntu.com/ubuntu/20260917T000000Z/pool/main/b/binutils/libctf0_2.42-4ubuntu2.10_amd64.deb", "sha256": "7ec86d697c3668503c85f308a6832f092075b5880ad002f22185264da0bd4645", "size": 94474},
    {"url": "https://snapshot.ubuntu.com/ubuntu/20260917T000000Z/pool/main/g/gcc-13/libgcc-13-dev_13.3.0-6ubuntu2%7e24.04.1_amd64.deb", "sha256": "cd689db2691edaa10f37329307292796bb599e722e0505c79e14caaa1fe9a93a", "size": 2680642},
    {"url": "https://snapshot.ubuntu.com/ubuntu/20260917T000000Z/pool/main/g/gcc-14/libgomp1_14.2.0-4ubuntu2%7e24.04.1_amd64.deb", "sha256": "e8a95ec58125b4933597f30ff56c2ae10edf90f287262e366d4b6edea3019144", "size": 148062},
    {"url": "https://snapshot.ubuntu.com/ubuntu/20260917T000000Z/pool/main/b/binutils/libgprofng0_2.42-4ubuntu2.10_amd64.deb", "sha256": "1b7e3c2fc162e8358ca6e5a3fffdb4d0d632f790630323215841bb36a63c0ab8", "size": 848684},
    {"url": "https://snapshot.ubuntu.com/ubuntu/20260917T000000Z/pool/main/g/gcc-14/libhwasan0_14.2.0-4ubuntu2%7e24.04.1_amd64.deb", "sha256": "2195318cfe68fe16b601913ef7b33c9a900372f57861643fdc9ae6fef84534cd", "size": 1640706},
    {"url": "https://snapshot.ubuntu.com/ubuntu/20260917T000000Z/pool/main/i/isl/libisl23_0.26-3build1.1_amd64.deb", "sha256": "4e040926e50fb961fae9bf95660189d468336a4a17bc321872c434fc8f777e7f", "size": 679812},
    {"url": "https://snapshot.ubuntu.com/ubuntu/20260917T000000Z/pool/main/g/gcc-14/libitm1_14.2.0-4ubuntu2%7e24.04.1_amd64.deb", "sha256": "1fca498129dd3510294809d77ee754f72a9de281111200e9b7b9a5adf37faa9f", "size": 29702},
    {"url": "https://snapshot.ubuntu.com/ubuntu/20260917T000000Z/pool/main/j/jansson/libjansson4_2.14-2build2_amd64.deb", "sha256": "0cf79113f5d193ce9af2be2ff4b2c3b30dd4e55a0b6c47f7d28f6c849ff3aa60", "size": 32830},
    {"url": "https://snapshot.ubuntu.com/ubuntu/20260917T000000Z/pool/main/g/gcc-14/liblsan0_14.2.0-4ubuntu2%7e24.04.1_amd64.deb", "sha256": "dc0c2a1a053e833ba4d71e1ec2ba4244fe301761ad4a91d6725f927a52d86a14", "size": 1321652},
    {"url": "https://snapshot.ubuntu.com/ubuntu/20260917T000000Z/pool/main/m/mpclib3/libmpc3_1.3.1-1build1.1_amd64.deb", "sha256": "cebe6098bb3d66fdacac9dc6fe406a651216d9c00f27c3f9c159d15d96cdf864", "size": 54636},
    {"url": "https://snapshot.ubuntu.com/ubuntu/20260917T000000Z/pool/main/m/mpfr4/libmpfr6_4.2.1-1build1.1_amd64.deb", "sha256": "aebc1c8b69a1f98bb43dfc268daecd181116dbf40b13ee4e822eb4bdd52b493a", "size": 353020},
    {"url": "https://snapshot.ubuntu.com/ubuntu/20260917T000000Z/pool/main/g/gcc-14/libquadmath0_14.2.0-4ubuntu2%7e24.04.1_amd64.deb", "sha256": "dc8f0ca542e09d662f29370c8393c016440dd4bc5c996c5fcc19f632b63ce3b0", "size": 153316},
    {"url": "https://snapshot.ubuntu.com/ubuntu/20260917T000000Z/pool/main/b/binutils/libsframe1_2.42-4ubuntu2.10_amd64.deb", "sha256": "72093fb456864db55f1352bfa5e952a94f7abaff64e71dff1fbf001db1984564", "size": 15724},
    {"url": "https://snapshot.ubuntu.com/ubuntu/20260917T000000Z/pool/main/g/gcc-14/libtsan2_14.2.0-4ubuntu2%7e24.04.1_amd64.deb", "sha256": "8cbcc9b3ae5ef23b449383d47a9035b27596e307d7dce7df9b83d47a7acd1d91", "size": 2771910},
    {"url": "https://snapshot.ubuntu.com/ubuntu/20260917T000000Z/pool/main/g/gcc-14/libubsan1_14.2.0-4ubuntu2%7e24.04.1_amd64.deb", "sha256": "a16dea3abe2dcac99bcfae27e7e5672fde64573c3c170dcb0cd55631238f9814", "size": 1183812},
    {"url": "https://snapshot.ubuntu.com/ubuntu/20260917T000000Z/pool/main/m/make-dfsg/make_4.3-4.1build2_amd64.deb", "sha256": "1fe6a815b56c7b6e9ce4086a363f09444bbd0a0d30e230c453d0b78e44b57a99", "size": 179752},
]
