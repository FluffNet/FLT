# Third-party notices

## KMSCON

FLT is a Rust reimplementation based on [KMSCON](https://github.com/kmscon/kmscon). KMSCON's MIT notice and upstream author credits are preserved in [KMSCON-LICENSE](assets/KMSCON-LICENSE). FLT's build uses its own Rust console code. The KMSCON C code, its LGPL ccan hash table, and its bundled Unifont data are outside the FLT source and package.

## Embedded fonts

- **Hack 3.003.** FLT embeds rasterized regular and bold glyphs. The [Hack notice](assets/Hack-LICENSE) includes the MIT and Bitstream Vera terms.
- **DejaVu Sans Mono.** Additional rasterized glyphs come from DejaVu. The [DejaVu notice](assets/DejaVu-LICENSE) includes the Bitstream Vera and Arev terms.
- **VGA bitmap fallback.** The basic Latin, box drawing, and block glyphs in `src/builtin_font.rs` come from Daniel Hepper's [public-domain font8x8 collection](https://github.com/dhepper/font8x8), based on work by Marcel Sondaar and IBM.

FLT distributes the font bitmaps as part of the terminal. An optional GNU Unifont HEX file can be supplied by the system administrator under its own license.

## Rust

The executable includes code from the freestanding Rust toolchain. The package includes the compiler distribution's library copyright notices and their accompanying license texts under `/usr/share/licenses/flt/rust/`.

These notices apply to the upstream components they identify.
