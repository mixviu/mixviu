// SPDX-License-Identifier: MIT OR Apache-2.0
mod verify;
// Disposable SFTP v3 wire client. No sftp CLI output parsing.
use std::{
    fs::File,
    io::{self, Read, Write},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    time::Instant,
};
type R<T> = Result<T, Box<dyn std::error::Error>>;
fn u32b(b: &mut Vec<u8>, n: u32) {
    b.extend(n.to_be_bytes())
}
fn string(b: &mut Vec<u8>, s: &[u8]) {
    u32b(b, s.len() as u32);
    b.extend(s)
}
struct Packet {
    b: Vec<u8>,
    p: usize,
}
impl Packet {
    fn n(&mut self) -> u32 {
        let n = u32::from_be_bytes(self.b[self.p..self.p + 4].try_into().unwrap());
        self.p += 4;
        n
    }
    fn wide(&mut self) -> u64 {
        let n = u64::from_be_bytes(self.b[self.p..self.p + 8].try_into().unwrap());
        self.p += 8;
        n
    }
    fn s(&mut self) -> Vec<u8> {
        let n = self.n() as usize;
        let b = self.b[self.p..self.p + n].to_vec();
        self.p += n;
        b
    }
    fn attrs(&mut self) -> (u64, u32, u32) {
        let f = self.n();
        let size = if f & 1 != 0 { self.wide() } else { 0 };
        if f & 2 != 0 {
            self.n();
            self.n();
        }
        let mode = if f & 4 != 0 { self.n() } else { 0 };
        let mut mtime = 0;
        if f & 8 != 0 {
            self.n();
            mtime = self.n();
        }
        if f & 0x80000000 != 0 {
            let n = self.n();
            for _ in 0..n {
                self.s();
                self.s();
            }
        }
        (size, mtime, mode)
    }
}
struct Sftp {
    child: Child,
    input: ChildStdin,
    output: ChildStdout,
    id: u32,
}
impl Drop for Sftp {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
impl Sftp {
    fn connect(config: &str) -> R<Self> {
        let mut child = Command::new("ssh")
            .args([
                "-F",
                config,
                "-oBatchMode=yes",
                "-oStrictHostKeyChecking=yes",
                "-s",
                "fixture",
                "sftp",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let mut s = Self {
            input: child.stdin.take().unwrap(),
            output: child.stdout.take().unwrap(),
            child,
            id: 0,
        };
        s.send_raw(&[1, 0, 0, 0, 3])?;
        let p = s.recv()?;
        if p.b[0] != 2 {
            return Err("no SFTP VERSION".into());
        }
        Ok(s)
    }
    fn send_raw(&mut self, b: &[u8]) -> R<()> {
        self.input.write_all(&(b.len() as u32).to_be_bytes())?;
        self.input.write_all(b)?;
        self.input.flush()?;
        Ok(())
    }
    fn send(&mut self, kind: u8, b: Vec<u8>) -> R<u32> {
        self.id += 1;
        let mut out = vec![kind];
        u32b(&mut out, self.id);
        out.extend(b);
        self.send_raw(&out)?;
        Ok(self.id)
    }
    fn recv(&mut self) -> R<Packet> {
        let mut n = [0; 4];
        self.output.read_exact(&mut n)?;
        let n = u32::from_be_bytes(n) as usize;
        if n > 16 * 1024 * 1024 {
            return Err("oversize SFTP packet".into());
        }
        let mut b = vec![0; n];
        self.output.read_exact(&mut b)?;
        Ok(Packet { b, p: 1 })
    }
    fn reply(&mut self, id: u32) -> R<Packet> {
        let mut p = self.recv()?;
        if p.n() != id {
            return Err("SFTP id mismatch".into());
        }
        Ok(p)
    }
    fn call(&mut self, k: u8, b: Vec<u8>) -> R<Packet> {
        let id = self.send(k, b)?;
        self.reply(id)
    }
    fn status(p: &mut Packet) -> R<()> {
        if p.b[0] != 101 {
            return Err("expected STATUS".into());
        }
        let code = p.n();
        if code != 0 {
            return Err(format!("SFTP status {code}: {}", String::from_utf8_lossy(&p.s())).into());
        }
        Ok(())
    }
    fn one(&mut self, k: u8, path: &str) -> R<Packet> {
        let mut b = vec![];
        string(&mut b, path.as_bytes());
        self.call(k, b)
    }
    fn close(&mut self, h: &[u8]) -> R<()> {
        let mut b = vec![];
        string(&mut b, h);
        Self::status(&mut self.call(4, b)?)
    }
    fn handle(p: &mut Packet) -> R<Vec<u8>> {
        if p.b[0] == 102 {
            Ok(p.s())
        } else {
            Self::status(p)?;
            Err("missing handle".into())
        }
    }
    fn list(&mut self, path: &str) -> R<Vec<(Vec<u8>, u64, u32, u32, u32)>> {
        let h = Self::handle(&mut self.one(11, path)?)?;
        let mut entries = Vec::new();
        loop {
            let mut b = vec![];
            string(&mut b, &h);
            let mut p = self.call(12, b)?;
            if p.b[0] == 101 {
                if p.n() == 1 {
                    break;
                }
                return Err("readdir failed".into());
            }
            if p.b[0] != 104 {
                return Err("expected NAME".into());
            }
            let n = p.n();
            for _ in 0..n {
                let name = p.s();
                p.s();
                let (size, mtime, mode) = p.attrs();
                if name != b"." && name != b".." {
                    entries.push((name, size, mtime, mode, mode & 0o170000));
                }
            }
        }
        self.close(&h)?;
        Ok(entries)
    }
    fn stat(&mut self, path: &str) -> R<(u64, u32, u32)> {
        let mut p = self.one(17, path)?;
        if p.b[0] != 105 {
            Self::status(&mut p)?;
            return Err("missing ATTRS".into());
        }
        Ok(p.attrs())
    }
    fn mutation(&mut self, k: u8, path: &str, to: Option<&str>) -> R<()> {
        let mut b = vec![];
        string(&mut b, path.as_bytes());
        if let Some(to) = to {
            string(&mut b, to.as_bytes())
        }
        if k == 14 {
            u32b(&mut b, 0)
        }
        Self::status(&mut self.call(k, b)?)
    }
    fn transfer(
        &mut self,
        remote: &str,
        local: &str,
        upload: bool,
        progress: &mut dyn FnMut(u64) -> bool,
    ) -> R<u64> {
        let size = if upload {
            std::fs::metadata(local)?.len()
        } else {
            self.stat(remote)?.0
        };
        let mut b = vec![];
        string(&mut b, remote.as_bytes());
        u32b(&mut b, if upload { 2 | 8 | 16 } else { 1 });
        u32b(&mut b, 0);
        let h = Self::handle(&mut self.call(3, b)?)?;
        let mut file = if upload {
            File::open(local)?
        } else {
            File::create(local)?
        };
        let result = (|| {
            let mut done = 0;
            while done < size {
                let mut pending = vec![];
                let mut offset = done;
                for _ in 0..64 {
                    if offset >= size {
                        break;
                    }
                    let n = (size - offset).min(32768) as usize;
                    let mut b = vec![];
                    string(&mut b, &h);
                    b.extend(offset.to_be_bytes());
                    if upload {
                        let mut data = vec![0; n];
                        file.read_exact(&mut data)?;
                        string(&mut b, &data)
                    } else {
                        u32b(&mut b, n as u32)
                    }
                    pending.push((self.send(if upload { 6 } else { 5 }, b)?, n));
                    offset += n as u64;
                }
                for (id, n) in pending {
                    let mut p = self.reply(id)?;
                    if upload {
                        Self::status(&mut p)?;
                    } else {
                        if p.b[0] != 103 {
                            return Err("expected DATA".into());
                        }
                        let data = p.s();
                        if data.len() != n {
                            return Err("short SFTP read (lab requires regular stable file)".into());
                        }
                        file.write_all(&data)?;
                    }
                    done += n as u64;
                }
                if !progress(done) {
                    return Err("cancelled".into());
                }
            }
            Ok(done)
        })();
        let closed = self.close(&h);
        match result {
            Ok(n) => {
                closed?;
                Ok(n)
            }
            Err(e) => {
                let _ = self.child.kill();
                Err(e)
            }
        }
    }
}
fn main() -> R<()> {
    let a: Vec<_> = std::env::args().collect();
    let t = Instant::now();
    let mut s = Sftp::connect(&a[1])?;
    println!("connect_ms={}", t.elapsed().as_secs_f64() * 1000.);
    let root = &a[2];
    let t = Instant::now();
    assert_eq!(s.list(&format!("{root}/entries"))?.len(), 10000);
    println!("list_ms={}", t.elapsed().as_secs_f64() * 1000.);
    s.mutation(14, &format!("{root}/scratch"), None)?;
    s.mutation(
        18,
        &format!("{root}/scratch"),
        Some(&format!("{root}/renamed")),
    )?;
    s.mutation(15, &format!("{root}/renamed"), None)?;
    for upload in [false, true] {
        let t = Instant::now();
        let n = s.transfer(
            &format!("{root}/{}", if upload { "upload-a" } else { "payload" }),
            &a[3],
            upload,
            &mut |_| true,
        )?;
        println!(
            "{}_bytes={n} seconds={}",
            if upload { "up" } else { "down" },
            t.elapsed().as_secs_f64()
        );
    }
    verify::same(format!("{root}/payload"), &a[3])?;
    verify::same(format!("{root}/payload"), format!("{root}/upload-a"))?;
    s.mutation(13, &format!("{root}/upload-a"), None)?;
    assert!(
        s.transfer(&format!("{root}/payload"), &a[3], false, &mut |_| false)
            .unwrap_err()
            .to_string()
            .contains("cancelled")
    );
    Ok(())
}
