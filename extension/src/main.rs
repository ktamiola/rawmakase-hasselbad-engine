//! The Hasselblad engine extension's program.
#![forbid(unsafe_code)]

fn main() -> std::io::Result<()> {
    hb_rawmakase_ext::extension().run()
}
