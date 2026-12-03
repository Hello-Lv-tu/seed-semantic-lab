use anyhow::{Context, Result, bail};
use encoding_rs::{GB18030, UTF_16BE, UTF_16LE};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

pub fn format_time(ts: i64) -> String {
    let secs = ts.max(0) as u64;
    let dt = chrono::DateTime::<chrono::Local>::from(UNIX_EPOCH + Duration::from_secs(secs));
    dt.format("%Y-%m-%d %H:%M").to_string()
}

pub fn short_id(id: &str) -> String {
    id.chars().take(8).collect()
}

pub fn one_line(text: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut last_space = false;
    for ch in text.chars() {
        if out.chars().count() >= max_chars {
            out.push('…');
            break;
        }
        if ch.is_whitespace() {
            if !last_space {
                out.push(' ');
                last_space = true;
            }
        } else {
            out.push(ch);
            last_space = false;
        }
    }
    out.trim().to_string()
}

pub fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max_chars).collect();
    out.push_str("\n… [truncated]");
    out
}

pub fn truncate_bytes(text: &str, max_bytes: usize) -> (String, bool) {
    if text.len() <= max_bytes {
        return (text.to_string(), false);
    }
    let mut cut = max_bytes.min(text.len());
    while cut > 0 && !text.is_char_boundary(cut) {
        cut -= 1;
    }
    (text[..cut].to_string(), true)
}

pub fn human_bytes(n: u64) -> String {
    if n < 1024 {
        return format!("{n} B");
    }
    if n < 1024 * 1024 {
        return format!("{:.1} KB", n as f64 / 1024.0);
    }
    format!("{:.1} MB", n as f64 / (1024.0 * 1024.0))
}

pub fn resolve_path(cwd: &Path, input: &str) -> PathBuf {
    let p = Path::new(input);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        cwd.join(p)
    }
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                let depth = out.components().count();
                let has_root = out.has_root();
                if depth > usize::from(has_root) {
                    out.pop();
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

pub fn absolute_path(cwd: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        normalize_lexical(path)
    } else {
        normalize_lexical(&cwd.join(path))
    }
}

pub fn display_path(cwd: &Path, path: &Path) -> String {
    let abs = absolute_path(cwd, path);
    let cwd_abs = absolute_path(
        &std::env::current_dir().unwrap_or_else(|_| cwd.to_path_buf()),
        cwd,
    );
    if let Ok(rel) = abs.strip_prefix(&cwd_abs) {
        if rel.as_os_str().is_empty() {
            return ".".to_string();
        }
        return rel.to_string_lossy().replace('\\', "/");
    }
    abs.to_string_lossy().to_string()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextEncoding {
    Utf8,
    Utf16Le,
    Utf16Be,
    Gb18030,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineEnding {
    Lf,
    Crlf,
}

#[derive(Clone, Debug)]
pub struct DecodedText {
    pub text: String,
    pub encoding: TextEncoding,
    pub bom: bool,
    pub eol: LineEnding,
}

impl DecodedText {
    pub fn label(&self) -> &'static str {
        match self.encoding {
            TextEncoding::Utf8 => "UTF-8",
            TextEncoding::Utf16Le => "UTF-16LE",
            TextEncoding::Utf16Be => "UTF-16BE",
            TextEncoding::Gb18030 => "GB18030",
        }
    }
}

pub fn looks_binary(bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return false;
    }
    let sample = &bytes[..bytes.len().min(8192)];
    let nul = sample.iter().filter(|b| **b == 0).count();
    nul * 100 / sample.len() > 10
}

pub fn decode_text(bytes: &[u8]) -> Result<DecodedText> {
    if bytes.is_empty() {
        return Ok(DecodedText {
            text: String::new(),
            encoding: TextEncoding::Utf8,
            bom: false,
            eol: LineEnding::Lf,
        });
    }

    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        let text = std::str::from_utf8(rest)
            .context("文件带有 UTF-8 BOM，但内容不是有效 UTF-8")?
            .to_string();
        return Ok(finish_decoded(text, TextEncoding::Utf8, true));
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let (text, had_errors) = UTF_16LE.decode_without_bom_handling(rest);
        if had_errors {
            bail!("文件带有 UTF-16LE BOM，但内容无法解码");
        }
        return Ok(finish_decoded(
            text.into_owned(),
            TextEncoding::Utf16Le,
            true,
        ));
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let (text, had_errors) = UTF_16BE.decode_without_bom_handling(rest);
        if had_errors {
            bail!("文件带有 UTF-16BE BOM，但内容无法解码");
        }
        return Ok(finish_decoded(
            text.into_owned(),
            TextEncoding::Utf16Be,
            true,
        ));
    }

    if looks_binary(bytes) {
        // UTF-16 without BOM is full of NUL bytes; try it before declaring binary.
        if let Some(decoded) = try_utf16_without_bom(bytes) {
            return Ok(decoded);
        }
        bail!("文件看起来是二进制内容，未作为文本读取");
    }

    if let Ok(text) = std::str::from_utf8(bytes) {
        return Ok(finish_decoded(text.to_string(), TextEncoding::Utf8, false));
    }

    if let Some(text) = GB18030.decode_without_bom_handling_and_without_replacement(bytes) {
        return Ok(finish_decoded(
            text.into_owned(),
            TextEncoding::Gb18030,
            false,
        ));
    }

    bail!("文件不是 UTF-8、UTF-16 或可识别的 GB18030 文本")
}

fn try_utf16_without_bom(bytes: &[u8]) -> Option<DecodedText> {
    if bytes.len() < 4 || !bytes.len().is_multiple_of(2) {
        return None;
    }
    let even_nul = bytes.iter().step_by(2).filter(|b| **b == 0).count();
    let odd_nul = bytes.iter().skip(1).step_by(2).filter(|b| **b == 0).count();
    let pairs = bytes.len() / 2;
    if odd_nul * 2 < pairs && even_nul * 2 < pairs {
        return None;
    }
    if odd_nul >= even_nul {
        let (text, had_errors) = UTF_16LE.decode_without_bom_handling(bytes);
        if !had_errors {
            return Some(finish_decoded(
                text.into_owned(),
                TextEncoding::Utf16Le,
                false,
            ));
        }
    } else {
        let (text, had_errors) = UTF_16BE.decode_without_bom_handling(bytes);
        if !had_errors {
            return Some(finish_decoded(
                text.into_owned(),
                TextEncoding::Utf16Be,
                false,
            ));
        }
    }
    None
}

fn finish_decoded(text: String, encoding: TextEncoding, bom: bool) -> DecodedText {
    let eol = detect_eol(&text);
    DecodedText {
        text,
        encoding,
        bom,
        eol,
    }
}

pub fn detect_eol(text: &str) -> LineEnding {
    let crlf = text.matches("\r\n").count();
    let lf = text.matches('\n').count();
    if crlf > 0 && crlf * 2 >= lf {
        LineEnding::Crlf
    } else {
        LineEnding::Lf
    }
}

pub fn apply_eol(text: &str, eol: LineEnding) -> String {
    match eol {
        LineEnding::Lf => text.replace("\r\n", "\n"),
        LineEnding::Crlf => {
            let normalized = text.replace("\r\n", "\n");
            normalized.replace('\n', "\r\n")
        }
    }
}

pub fn read_text_file(path: &Path) -> Result<DecodedText> {
    let bytes = std::fs::read(path).with_context(|| format!("读取文件失败: {}", path.display()))?;
    decode_text(&bytes).with_context(|| format!("解码文件失败: {}", path.display()))
}

pub fn write_text_file(path: &Path, text: &str, existing: Option<&DecodedText>) -> Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("创建目录失败: {}", parent.display()))?;
    }

    let encoding = existing.map(|f| f.encoding).unwrap_or(TextEncoding::Utf8);
    let bom = existing.map(|f| f.bom).unwrap_or(false);
    let eol = existing.map(|f| f.eol).unwrap_or(LineEnding::Lf);
    let text = apply_eol(text, eol);

    let bytes: Vec<u8> = match encoding {
        TextEncoding::Utf8 => {
            let mut out = Vec::with_capacity(text.len() + 3);
            if bom {
                out.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
            }
            out.extend_from_slice(text.as_bytes());
            out
        }
        TextEncoding::Utf16Le => {
            let mut out = Vec::with_capacity(text.len() * 2 + 2);
            if bom {
                out.extend_from_slice(&[0xFF, 0xFE]);
            }
            for unit in text.encode_utf16() {
                out.extend_from_slice(&unit.to_le_bytes());
            }
            out
        }
        TextEncoding::Utf16Be => {
            let mut out = Vec::with_capacity(text.len() * 2 + 2);
            if bom {
                out.extend_from_slice(&[0xFE, 0xFF]);
            }
            for unit in text.encode_utf16() {
                out.extend_from_slice(&unit.to_be_bytes());
            }
            out
        }
        TextEncoding::Gb18030 => {
            let (encoded, _, had_errors) = GB18030.encode(&text);
            if had_errors {
                bail!("内容无法用 GB18030 编码写回");
            }
            encoded.into_owned()
        }
    };

    std::fs::write(path, bytes).with_context(|| format!("写入文件失败: {}", path.display()))
}

pub fn decode_console(bytes: &[u8]) -> String {
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.to_string();
    }
    let (text, _) = GB18030.decode_without_bom_handling(bytes);
    text.into_owned()
}

pub fn estimate_tokens(text: &str) -> u64 {
    let mut tokens = 0u64;
    let mut ascii_run = 0u64;
    for ch in text.chars() {
        if ch.is_ascii() {
            ascii_run += 1;
            if ascii_run == 4 {
                tokens += 1;
                ascii_run = 0;
            }
        } else {
            if ascii_run > 0 {
                tokens += 1;
                ascii_run = 0;
            }
            tokens += 1;
        }
    }
    if ascii_run > 0 {
        tokens += 1;
    }
    tokens
}

pub fn is_cjk(ch: char) -> bool {
    matches!(
        ch as u32,
        0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0x3040..=0x30FF
            | 0xAC00..=0xD7AF
            | 0xF900..=0xFAFF
    )
}

pub fn line_count(text: &str) -> usize {
    if text.is_empty() {
        0
    } else {
        text.lines().count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_crlf_and_lf() {
        assert_eq!(detect_eol("a\r\nb\r\n"), LineEnding::Crlf);
        assert_eq!(detect_eol("a\nb\n"), LineEnding::Lf);
        assert_eq!(apply_eol("a\nb", LineEnding::Crlf), "a\r\nb");
    }

    #[test]
    fn decodes_utf8_bom() {
        let d = decode_text(b"\xEF\xBB\xBFhello").unwrap();
        assert_eq!(d.text, "hello");
        assert!(d.bom);
    }

    #[test]
    fn decodes_utf16le_bom() {
        let mut bytes = vec![0xFF, 0xFE];
        for unit in "你好".encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        let d = decode_text(&bytes).unwrap();
        assert_eq!(d.text, "你好");
        assert_eq!(d.encoding, TextEncoding::Utf16Le);
    }

    #[test]
    fn token_estimate_is_nonzero() {
        assert!(estimate_tokens("hello world") > 0);
        assert!(estimate_tokens("你好世界") >= 4);
    }
}
