//! 极简 JPEG EXIF 拍摄时间解析。
//!
//! 作品默认名要用「图片创建时间」，最可靠的来源是相机写入的
//! `DateTimeOriginal`（EXIF 0x9003）。这里只做一件事：从 JPEG 的 APP1 段里
//! 读出拍摄时间并按 `yyyy-MM-dd HH:mm:ss` 归一化；读不到或格式不合法返回
//! `None`，由调用方回退到客户端上报的时间或上传时间。
//!
//! EXIF 的时间没有时区，是相机本地墙上时间。我们原样保留这些数字，
//! 不做时区换算——照片上写的是几点，标题就是几点。

use chrono::{Datelike, NaiveDateTime};

/// 从 JPEG 字节流里取图片创建时间，返回 `yyyy-MM-dd HH:mm:ss`。
pub fn datetime(data: &[u8]) -> Option<String> {
    let tiff = app1_exif(data)?;
    let raw = parse_tiff(tiff)?;
    normalize(&raw)
}

/// 找 APP1 里的 `Exif\0\0`，返回其后的 TIFF 数据。
fn app1_exif(data: &[u8]) -> Option<&[u8]> {
    if data.len() < 4 || data[0] != 0xFF || data[1] != 0xD8 {
        return None;
    }
    let mut i = 2usize;
    while i + 4 <= data.len() {
        if data[i] != 0xFF {
            return None;
        }
        let marker = data[i + 1];
        // 0xFF 是填充字节，跳到下一个 marker 再判
        if marker == 0xFF {
            i += 1;
            continue;
        }
        // 无长度的 marker
        if marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            i += 2;
            continue;
        }
        // SOS / EOI 之后不会再有 APP1
        if marker == 0xDA || marker == 0xD9 {
            return None;
        }
        let len = u16::from_be_bytes([data[i + 2], data[i + 3]]) as usize;
        if len < 2 || i + 2 + len > data.len() {
            return None;
        }
        let seg = &data[i + 4..i + 2 + len];
        if marker == 0xE1 && seg.len() >= 6 && &seg[..6] == b"Exif\0\0" {
            return Some(&seg[6..]);
        }
        i += 2 + len;
    }
    None
}

/// 解析 TIFF 头与 IFD，优先 Exif 子 IFD 的 DateTimeOriginal/DateTimeDigitized，
/// 其次 IFD0 的 DateTime（0x0132）。
fn parse_tiff(t: &[u8]) -> Option<String> {
    if t.len() < 8 {
        return None;
    }
    let le = match &t[..2] {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    if u16_at(t, 2, le)? != 42 {
        return None;
    }
    let ifd0 = u32_at(t, 4, le)? as usize;

    let mut fallback: Option<String> = None;
    for e in ifd_entries(t, ifd0, le)? {
        match e.tag {
            0x8769 => {
                let Some(off) = value_u32(&e) else {
                    continue;
                };
                let Some(entries) = ifd_entries(t, off as usize, le) else {
                    continue;
                };
                for sub in entries {
                    if sub.tag == 0x9003 || sub.tag == 0x9004 {
                        if let Some(s) = ascii_value(t, &sub, le) {
                            if normalize(&s).is_some() {
                                return Some(s);
                            }
                        }
                    }
                }
            }
            0x0132 => {
                if let Some(s) = ascii_value(t, &e, le) {
                    if normalize(&s).is_some() {
                        fallback = Some(s);
                    }
                }
            }
            _ => {}
        }
    }
    fallback
}

struct Entry {
    tag: u16,
    typ: u16,
    count: u32,
    /// 4 字节 value/offset 字段的原始数值（按 TIFF 字节序读出）
    value: u32,
}

/// 读取一个 IFD 的全部 12 字节 entry。EXIF 的 IFD 都很小，超过 256 条按损坏处理。
fn ifd_entries(t: &[u8], off: usize, le: bool) -> Option<Vec<Entry>> {
    let count = u16_at(t, off, le)? as usize;
    if count > 256 {
        return None;
    }
    let start = off.checked_add(2)?;
    let end = start.checked_add(count.checked_mul(12)?)?;
    if end > t.len() {
        return None;
    }
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let p = start + i * 12;
        out.push(Entry {
            tag: u16_at(t, p, le)?,
            typ: u16_at(t, p + 2, le)?,
            count: u32_at(t, p + 4, le)?,
            value: u32_at(t, p + 8, le)?,
        });
    }
    Some(out)
}

/// 取 LONG 型（type=4,count=1）的值，用于 Exif 子 IFD 指针。
/// 4 字节正好内联在 value 字段里，无需再解引用。
fn value_u32(e: &Entry) -> Option<u32> {
    (e.typ == 4 && e.count == 1).then_some(e.value)
}

/// 取 ASCII 型字段。count<=4 时值内联在 entry 的 value 字段里，否则 value 是偏移。
fn ascii_value(t: &[u8], e: &Entry, le: bool) -> Option<String> {
    if e.typ != 2 || e.count == 0 || e.count > 64 {
        return None;
    }
    let n = e.count as usize;
    let bytes: Vec<u8> = if n <= 4 {
        // 内联值：value 字段按字节序还原后取前 n 个字节
        let raw = if le {
            e.value.to_le_bytes()
        } else {
            e.value.to_be_bytes()
        };
        raw[..n].to_vec()
    } else {
        let off = e.value as usize;
        t.get(off..off.checked_add(n)?)?.to_vec()
    };
    String::from_utf8(bytes).ok()
}

/// 把 `2021:11:19 20:42:58` 归一化成 `2021-11-19 20:42:58`。
/// 手机/相机偶尔写入 `0000:00:00 00:00:00` 之类的无效值，这里一并拒绝。
fn normalize(s: &str) -> Option<String> {
    let s = s.trim_end_matches('\0').trim();
    if s.len() < 19 || !s.is_char_boundary(19) {
        return None;
    }
    let head = &s[..19];
    let dt = NaiveDateTime::parse_from_str(head, "%Y:%m:%d %H:%M:%S").ok()?;
    if !(1900..=2100).contains(&dt.year()) {
        return None;
    }
    Some(dt.format("%Y-%m-%d %H:%M:%S").to_string())
}

fn u16_at(t: &[u8], off: usize, le: bool) -> Option<u16> {
    let b = t.get(off..off.checked_add(2)?)?;
    Some(if le {
        u16::from_le_bytes([b[0], b[1]])
    } else {
        u16::from_be_bytes([b[0], b[1]])
    })
}

fn u32_at(t: &[u8], off: usize, le: bool) -> Option<u32> {
    let b = t.get(off..off.checked_add(4)?)?;
    Some(if le {
        u32::from_le_bytes([b[0], b[1], b[2], b[3]])
    } else {
        u32::from_be_bytes([b[0], b[1], b[2], b[3]])
    })
}

#[cfg(test)]
mod tests {
    use super::normalize;

    #[test]
    fn normalizes_exif_time() {
        assert_eq!(
            normalize("2021:11:19 20:42:58").as_deref(),
            Some("2021-11-19 20:42:58")
        );
        assert_eq!(
            normalize("2021:11:19 20:42:58\0").as_deref(),
            Some("2021-11-19 20:42:58")
        );
    }

    #[test]
    fn rejects_invalid_time() {
        assert!(normalize("0000:00:00 00:00:00").is_none());
        assert!(normalize("2021:13:19 20:42:58").is_none());
        assert!(normalize("not a date").is_none());
    }
}
