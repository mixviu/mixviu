// SPDX-License-Identifier: MIT OR Apache-2.0
//! Oracle verification is outside each timed transfer.
pub fn same(a: impl AsRef<std::path::Path>, b: impl AsRef<std::path::Path>) -> std::io::Result<()> {
    use std::io::Read;
    let mut a = std::fs::File::open(a)?;
    let mut b = std::fs::File::open(b)?;
    assert_eq!(a.metadata()?.len(), b.metadata()?.len());
    let mut x = vec![0; 1048576];
    let mut y = vec![0; 1048576];
    loop {
        let n = a.read(&mut x)?;
        b.read_exact(&mut y[..n])?;
        assert_eq!(x[..n], y[..n]);
        if n == 0 {
            break;
        }
    }
    Ok(())
}
