//! 极简 ZIP 读写：只支持 store 与 deflate 两种方式，足够备份与导入使用。
//!
//! 不引入第三方 zip 库的原因：依赖越少，交叉编译与审计越省事；这里只需要
//! 「一串文件名 + 字节 → zip」和反向操作。

use anyhow::{anyhow, Result};
use std::io::{Read, Write};

const LOCAL: u32 = 0x0403_4b50;
const CENTRAL: u32 = 0x0201_4b50;
const EOCD: u32 = 0x0605_4b50;

fn crc32_table() -> &'static [u32; 256] {
    use std::sync::OnceLock;
    static TABLE: OnceLock<[u32; 256]> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut table = [0u32; 256];
        for (i, slot) in table.iter_mut().enumerate() {
            let mut c = i as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
            }
            *slot = c;
        }
        table
    })
}

pub fn crc32(data: &[u8]) -> u32 {
    let table = crc32_table();
    let mut crc = 0xFFFF_FFFFu32;
    for byte in data {
        crc = table[((crc ^ *byte as u32) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc ^ 0xFFFF_FFFF
}

struct Entry {
    name: String,
    method: u16,
    crc: u32,
    compressed: Vec<u8>,
    uncompressed_len: u32,
}

fn deflate_raw(data: &[u8]) -> Vec<u8> {
    use flate2::write::DeflateEncoder;
    use flate2::Compression;
    let mut encoder = DeflateEncoder::new(Vec::new(), Compression::new(6));
    if encoder.write_all(data).is_err() {
        return Vec::new();
    }
    encoder.finish().unwrap_or_default()
}

/// 打包为 zip。小于 512 字节的条目直接存储，避免压缩头开销。
pub fn zip_write(files: &[(String, Vec<u8>)]) -> Result<Vec<u8>> {
    let mut entries: Vec<Entry> = Vec::with_capacity(files.len());
    for (name, data) in files {
        if data.len() > u32::MAX as usize {
            return Err(anyhow!("文件过大无法打包: {name}"));
        }
        let crc = crc32(data);
        let (method, payload) = if data.len() >= 512 {
            let compressed = deflate_raw(data);
            if !compressed.is_empty() && compressed.len() < data.len() {
                (8u16, compressed)
            } else {
                (0u16, data.clone())
            }
        } else {
            (0u16, data.clone())
        };
        entries.push(Entry {
            name: name.clone(),
            method,
            crc,
            compressed: payload,
            uncompressed_len: data.len() as u32,
        });
    }

    let mut out = Vec::new();
    let mut central = Vec::new();
    for entry in &entries {
        let offset = out.len() as u32;
        let name = entry.name.as_bytes();
        out.extend_from_slice(&LOCAL.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0x0800u16.to_le_bytes()); // UTF-8 文件名
        out.extend_from_slice(&entry.method.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // time
        out.extend_from_slice(&0x21u16.to_le_bytes()); // date: 1980-01-01 + 1
        out.extend_from_slice(&entry.crc.to_le_bytes());
        out.extend_from_slice(&(entry.compressed.len() as u32).to_le_bytes());
        out.extend_from_slice(&entry.uncompressed_len.to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra len
        out.extend_from_slice(name);
        out.extend_from_slice(&entry.compressed);

        central.extend_from_slice(&CENTRAL.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes()); // made by
        central.extend_from_slice(&20u16.to_le_bytes()); // needed
        central.extend_from_slice(&0x0800u16.to_le_bytes());
        central.extend_from_slice(&entry.method.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0x21u16.to_le_bytes());
        central.extend_from_slice(&entry.crc.to_le_bytes());
        central.extend_from_slice(&(entry.compressed.len() as u32).to_le_bytes());
        central.extend_from_slice(&entry.uncompressed_len.to_le_bytes());
        central.extend_from_slice(&(name.len() as u16).to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes()); // extra
        central.extend_from_slice(&0u16.to_le_bytes()); // comment
        central.extend_from_slice(&0u16.to_le_bytes()); // disk
        central.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        central.extend_from_slice(&0u32.to_le_bytes()); // external attrs
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name);
    }

    let central_offset = out.len() as u32;
    out.extend_from_slice(&central);
    out.extend_from_slice(&EOCD.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(central.len() as u32).to_le_bytes());
    out.extend_from_slice(&central_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    Ok(out)
}

fn u16_at(data: &[u8], at: usize) -> Result<u16> {
    data.get(at..at + 2)
        .map(|b| u16::from_le_bytes([b[0], b[1]]))
        .ok_or_else(|| anyhow!("zip 结构损坏"))
}

fn u32_at(data: &[u8], at: usize) -> Result<u32> {
    data.get(at..at + 4)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .ok_or_else(|| anyhow!("zip 结构损坏"))
}

/// 解压 zip，返回 (文件名, 内容)。
///
/// 三条上限缺一不可，否则一个 60KB 的 deflate 炸弹就能把 2GB 的机器打爆：
/// 单条目解压后 64MB、整包解压后 256MB、条目数 4096。
pub fn zip_read(data: &[u8]) -> Result<Vec<(String, Vec<u8>)>> {
    const MAX_ENTRY: u64 = 64 * 1024 * 1024;
    const MAX_TOTAL: u64 = 256 * 1024 * 1024;
    const MAX_FILES: usize = 4096;

    if data.len() < 22 {
        return Err(anyhow!("不是有效的 zip 文件"));
    }
    // 从尾部找 EOCD
    let search_from = data.len().saturating_sub(66_000);
    let mut eocd = None;
    let mut i = data.len().saturating_sub(22);
    loop {
        if u32_at(data, i).map(|v| v == EOCD).unwrap_or(false) {
            eocd = Some(i);
            break;
        }
        if i <= search_from {
            break;
        }
        i -= 1;
    }
    let eocd = eocd.ok_or_else(|| anyhow!("找不到 zip 目录，文件可能不完整"))?;
    let count = u16_at(data, eocd + 10)? as usize;
    let mut offset = u32_at(data, eocd + 16)? as usize;

    let mut out: Vec<(String, Vec<u8>)> = Vec::new();
    let mut total_out: u64 = 0;

    for _ in 0..count {
        if out.len() >= MAX_FILES {
            return Err(anyhow!("压缩包内文件过多（上限 {MAX_FILES} 个）"));
        }
        if u32_at(data, offset)? != CENTRAL {
            break;
        }
        let method = u16_at(data, offset + 10)?;
        let comp_size = u32_at(data, offset + 20)? as usize;
        let declared = u32_at(data, offset + 24)? as u64;
        let name_len = u16_at(data, offset + 28)? as usize;
        let extra_len = u16_at(data, offset + 30)? as usize;
        let comment_len = u16_at(data, offset + 32)? as usize;
        let local_offset = u32_at(data, offset + 42)? as usize;
        let name = String::from_utf8_lossy(
            data.get(offset + 46..offset + 46 + name_len)
                .ok_or_else(|| anyhow!("zip 文件名越界"))?,
        )
        .to_string();
        offset += 46 + name_len + extra_len + comment_len;

        if name.ends_with('/') {
            continue;
        }
        if comp_size > MAX_ENTRY as usize {
            continue;
        }
        // 目录里声明的解压后大小先拦一道
        if declared > MAX_ENTRY {
            return Err(anyhow!("压缩包内单文件解压后超过 64MB，已拒绝导入"));
        }
        if u32_at(data, local_offset)? != LOCAL {
            continue;
        }
        let local_name_len = u16_at(data, local_offset + 26)? as usize;
        let local_extra = u16_at(data, local_offset + 28)? as usize;
        let start = local_offset + 30 + local_name_len + local_extra;
        let payload = data
            .get(start..start + comp_size)
            .ok_or_else(|| anyhow!("zip 数据越界"))?;

        let content = match method {
            0 => payload.to_vec(),
            8 => {
                // 声明的长度可以被伪造，真实解压量必须自己卡住
                let mut decoder =
                    flate2::read::DeflateDecoder::new(payload).take(MAX_ENTRY + 1);
                let mut buf = Vec::with_capacity((declared as usize).min(1 << 20));
                decoder.read_to_end(&mut buf)?;
                if buf.len() as u64 > MAX_ENTRY {
                    return Err(anyhow!("压缩包内单文件解压后超过 64MB，已拒绝导入"));
                }
                buf
            }
            _ => continue,
        };
        total_out = total_out.saturating_add(content.len() as u64);
        if total_out > MAX_TOTAL {
            return Err(anyhow!("压缩包解压后总体积超过 256MB，已拒绝导入"));
        }
        out.push((name, content));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let files = vec![
            ("a.md".to_string(), "hello 世界".as_bytes().to_vec()),
            ("dir/b.txt".to_string(), "x".repeat(4096).into_bytes()),
        ];
        let zip = zip_write(&files).unwrap();
        let back = zip_read(&zip).unwrap();
        assert_eq!(back.len(), 2);
        assert_eq!(back[0].1, files[0].1);
        assert_eq!(back[1].1, files[1].1);
    }
}
