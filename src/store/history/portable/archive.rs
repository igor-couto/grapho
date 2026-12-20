//! A deliberately narrow POSIX ustar profile. Only canonical regular-file
//! headers, zero padding and a two-block terminator are accepted. No extensions,
//! compression, link targets, directory entries or archive-controlled paths.
use super::*;
use tokio::io::{AsyncReadExt, BufReader, BufWriter};

pub(crate) const MAX_BYTES: u64 = 32 * 1024 * 1024 * 1024;
pub(super) const MAX_MANIFEST: u64 = 64 * 1024 * 1024;
pub(super) const MAX_OBJECTS: usize = 100_000;
const BLOCK: usize = 512;
const EMPTY: [u8; BLOCK] = [0; BLOCK];

pub(crate) struct Scratch(pub PathBuf);

impl Scratch {
    pub(crate) async fn new() -> io::Result<Self> {
        let path = std::env::temp_dir().join(format!("grapho-{}", Uuid::new_v4()));
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        builder.mode(0o700);
        builder.recursive(false).create(&path).await?;
        Ok(Self(path))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn header(name: &str, size: u64) -> io::Result<[u8; BLOCK]> {
    if name.len() > 100 || size >= 1 << 33 {
        return Err(bad("An entry exceeds the ustar size limit."));
    }
    let mut b = EMPTY;
    b[..name.len()].copy_from_slice(name.as_bytes());
    b[100..107].copy_from_slice(b"0000600");
    b[108..115].copy_from_slice(b"0000000");
    b[116..123].copy_from_slice(b"0000000");
    b[124..135].copy_from_slice(format!("{size:011o}").as_bytes());
    b[136..147].copy_from_slice(b"00000000000");
    b[148..156].fill(b' ');
    b[156] = b'0';
    b[257..265].copy_from_slice(b"ustar\x0000");
    let sum: u32 = b.iter().map(|&v| u32::from(v)).sum();
    b[148..154].copy_from_slice(format!("{sum:06o}").as_bytes());
    b[154] = 0;
    Ok(b)
}

fn padding(size: u64) -> usize {
    (BLOCK - size as usize % BLOCK) % BLOCK
}

pub(super) fn key_ok(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(super) async fn transfer(
    reader: &mut (impl tokio::io::AsyncRead + Unpin),
    writer: &mut (impl tokio::io::AsyncWrite + Unpin),
    mut size: u64,
    expected: &str,
) -> io::Result<()> {
    let mut hash = Sha256::new();
    let mut buf = vec![0; 128 * 1024];
    while size > 0 {
        let n = size.min(buf.len() as u64) as usize;
        reader.read_exact(&mut buf[..n]).await?;
        hash.update(&buf[..n]);
        writer.write_all(&buf[..n]).await?;
        size -= n as u64;
    }
    writer.flush().await?;
    if format!("{:x}", hash.finalize()) != expected {
        return Err(bad(
            "An object failed its integrity check. Export the Space again.",
        ));
    }
    Ok(())
}

pub(super) async fn pack(
    dir: &Path,
    manifest: &Manifest,
    paths: BTreeMap<String, PathBuf>,
) -> io::Result<()> {
    let data = serde_json::to_vec(manifest)?;
    if data.len() as u64 > MAX_MANIFEST || paths.len() > MAX_OBJECTS {
        return Err(bad("Too many versions or objects for one package."));
    }
    let mut out = BufWriter::new(fs::File::create_new(dir.join("package")).await?);
    let len = data.len() as u64;
    out.write_all(&header("manifest.json", len)?).await?;
    out.write_all(&data).await?;
    out.write_all(&EMPTY[..padding(len)]).await?;
    out.write_all(&header("manifest.sha256", 64)?).await?;
    out.write_all(digest(&data).as_bytes()).await?;
    out.write_all(&EMPTY[64..]).await?;
    let mut total = len + padding(len) as u64 + 5 * BLOCK as u64;
    for (key, path) in paths {
        let meta = fs::symlink_metadata(&path).await?;
        let size = meta.len();
        total = total
            .saturating_add(size)
            .saturating_add((BLOCK + padding(size)) as u64);
        if !meta.is_file() || total > MAX_BYTES {
            return Err(bad("Invalid object or package larger than 32 GiB."));
        }
        out.write_all(&header(&format!("objects/{key}"), size)?)
            .await?;
        transfer(&mut fs::File::open(path).await?, &mut out, size, &key).await?;
        out.write_all(&EMPTY[..padding(size)]).await?;
    }
    out.write_all(&[0; 2 * BLOCK]).await?;
    out.flush().await
}

pub(super) async fn unpack(dir: &Path) -> io::Result<(Manifest, BTreeMap<String, u64>)> {
    let mut input = BufReader::new(fs::File::open(dir.join("package")).await?);
    let mut data = Vec::new();
    let mut sizes = BTreeMap::new();
    let mut block = EMPTY;
    for i in 0.. {
        input.read_exact(&mut block).await?;
        if block == EMPTY && i >= 2 {
            input.read_exact(&mut block).await?;
            if block != EMPTY || input.read(&mut block).await? != 0 {
                return Err(bad("Unexpected data after the archive."));
            }
            break;
        }
        let name = std::str::from_utf8(&block[..100])
            .map_err(|_| bad("Invalid archive name."))?
            .trim_end_matches('\0');
        let size = std::str::from_utf8(&block[124..135])
            .ok()
            .and_then(|s| u64::from_str_radix(s, 8).ok())
            .ok_or_else(|| bad("Expected a .grapho archive."))?;
        if block != header(name, size)? {
            return Err(bad("Unsafe or damaged archive entry."));
        }
        match i {
            0 if name == "manifest.json" && size <= MAX_MANIFEST => {
                data.resize(size as usize, 0);
                input.read_exact(&mut data).await?;
            }
            1 if name == "manifest.sha256" && size == 64 => {
                let mut check = [0; 64];
                input.read_exact(&mut check).await?;
                if check != digest(&data).as_bytes() {
                    return Err(bad("Damaged Space manifest. Export it again."));
                }
            }
            0 | 1 => return Err(bad("Missing or oversized Space manifest.")),
            _ => {
                let key = name
                    .strip_prefix("objects/")
                    .filter(|s| key_ok(s))
                    .ok_or_else(|| bad("Unsafe archive entry."))?;
                if sizes.len() >= MAX_OBJECTS || sizes.insert(key.to_owned(), size).is_some() {
                    return Err(bad("Duplicate entry or too many objects."));
                }
                let mut file = fs::File::create_new(dir.join(key)).await?;
                transfer(&mut input, &mut file, size, key).await?;
            }
        }
        let pad = padding(size);
        input.read_exact(&mut block[..pad]).await?;
        if block[..pad] != EMPTY[..pad] {
            return Err(bad("Invalid archive padding."));
        }
    }
    let manifest: Manifest = serde_json::from_slice(&data)?;
    if manifest.version != 1 {
        return Err(bad(
            "Unsupported portable Space version. Update Grapho on both machines.",
        ));
    }
    if serde_json::to_vec(&manifest)? != data {
        return Err(bad("Noncanonical or duplicate manifest fields."));
    }
    Ok((manifest, sizes))
}
