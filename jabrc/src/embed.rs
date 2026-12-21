//! Self-contained executables: `jabr build app.jabr` writes app.exe, a copy of this native
//! Jabr toolchain with the program appended. When app.exe starts it finds the program,
//! compiles it to machine code and runs it, so it needs nothing else installed.
//!
//! Layout at the end of the file: program source, its file name, the two lengths as
//! little-endian u64 values, then the 8-byte marker below.

const MARKER: &[u8; 8] = b"JABRPRG1";
const TRAILER: usize = 8 + 8 + 8;

/// The executable without any embedded program, and the program if there is one.
fn split(bytes: &[u8]) -> (&[u8], Option<(String, String)>) {
    if bytes.len() < TRAILER || &bytes[bytes.len() - 8..] != MARKER {
        return (bytes, None);
    }
    let n = bytes.len();
    let src_len = u64::from_le_bytes(bytes[n - 24..n - 16].try_into().unwrap()) as usize;
    let name_len = u64::from_le_bytes(bytes[n - 16..n - 8].try_into().unwrap()) as usize;
    let total = src_len + name_len + TRAILER;
    if total > n {
        return (bytes, None);
    }
    let start = n - total;
    let src = String::from_utf8_lossy(&bytes[start..start + src_len]).into_owned();
    let name = String::from_utf8_lossy(&bytes[start + src_len..start + src_len + name_len]).into_owned();
    (&bytes[..start], Some((name, src)))
}

/// The program embedded in this executable, if it was made by `jabr build`.
pub fn embedded() -> Option<(String, String)> {
    let exe = std::env::current_exe().ok()?;
    let bytes = std::fs::read(exe).ok()?;
    split(&bytes).1
}

/// Write `out`: this toolchain plus the program (any program already embedded is replaced).
pub fn write(out: &std::path::Path, name: &str, src: &str) -> std::io::Result<()> {
    let exe = std::fs::read(std::env::current_exe()?)?;
    let (base, _) = split(&exe);
    let mut data = Vec::with_capacity(base.len() + src.len() + name.len() + TRAILER);
    data.extend_from_slice(base);
    data.extend_from_slice(src.as_bytes());
    data.extend_from_slice(name.as_bytes());
    data.extend_from_slice(&(src.len() as u64).to_le_bytes());
    data.extend_from_slice(&(name.len() as u64).to_le_bytes());
    data.extend_from_slice(MARKER);
    std::fs::write(out, data)
}

#[cfg(test)]
mod tests {
    #[test]
    fn round_trip() {
        let mut data = b"MZ fake executable".to_vec();
        let (src, name) = ("print(1)\n", "app.jabr");
        data.extend_from_slice(src.as_bytes());
        data.extend_from_slice(name.as_bytes());
        data.extend_from_slice(&(src.len() as u64).to_le_bytes());
        data.extend_from_slice(&(name.len() as u64).to_le_bytes());
        data.extend_from_slice(super::MARKER);
        let (base, prog) = super::split(&data);
        assert_eq!(base, b"MZ fake executable");
        assert_eq!(prog, Some((name.to_string(), src.to_string())));
        assert_eq!(super::split(b"no program here").1, None);
    }
}
