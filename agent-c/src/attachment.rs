use crate::model::Part;
use anyhow::{Context, Result, bail};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use std::path::{Path, PathBuf};
use uuid::Uuid;

const MAX_ATTACHMENT_BYTES: u64 = 25 * 1024 * 1024;

#[derive(Clone)]
pub struct AttachmentStore {
    root: PathBuf,
    max_bytes: u64,
}

impl AttachmentStore {
    pub fn new(root: PathBuf) -> Result<Self> {
        std::fs::create_dir_all(&root)
            .with_context(|| format!("创建附件目录失败: {}", root.display()))?;
        Ok(Self {
            root,
            max_bytes: MAX_ATTACHMENT_BYTES,
        })
    }

    pub async fn save_bytes(
        &self,
        session_id: &str,
        bytes: Vec<u8>,
        mime: String,
        name: Option<String>,
    ) -> Result<Part> {
        if bytes.len() as u64 > self.max_bytes {
            bail!(
                "附件过大: {} 字节，上限为 {} 字节",
                bytes.len(),
                self.max_bytes
            );
        }
        let id = Uuid::new_v4().to_string();
        let dir = self.root.join(safe_component(session_id));
        tokio::fs::create_dir_all(&dir)
            .await
            .with_context(|| format!("创建附件会话目录失败: {}", dir.display()))?;
        let path = dir.join(&id);
        tokio::fs::write(&path, &bytes)
            .await
            .with_context(|| format!("写入附件失败: {}", path.display()))?;
        Ok(Part::Image {
            attachment_id: id,
            mime,
            name,
        })
    }

    pub async fn import_path(
        &self,
        session_id: &str,
        path: &Path,
        require_image: bool,
    ) -> Result<Part> {
        let metadata = tokio::fs::metadata(path)
            .await
            .with_context(|| format!("读取附件信息失败: {}", path.display()))?;
        if !metadata.is_file() {
            bail!("附件不是文件: {}", path.display());
        }
        if metadata.len() > self.max_bytes {
            bail!(
                "附件过大: {}（{} 字节，上限 {} 字节）",
                path.display(),
                metadata.len(),
                self.max_bytes
            );
        }
        let bytes = tokio::fs::read(path)
            .await
            .with_context(|| format!("读取附件失败: {}", path.display()))?;
        let mime = detect_mime(&bytes, path);
        if let Some(mime) = &mime
            && mime.starts_with("image/")
        {
            let name = path.file_name().map(|n| n.to_string_lossy().to_string());
            return self.save_bytes(session_id, bytes, mime.clone(), name).await;
        }
        if require_image {
            bail!("不是可识别的图片文件: {}", path.display());
        }
        Ok(Part::File {
            path: path.to_string_lossy().to_string(),
            mime,
        })
    }

    pub async fn load_base64(&self, session_id: &str, attachment_id: &str) -> Result<String> {
        if !is_safe_id(attachment_id) {
            bail!("非法附件 ID");
        }
        let path = self
            .root
            .join(safe_component(session_id))
            .join(attachment_id);
        let bytes = tokio::fs::read(&path)
            .await
            .with_context(|| format!("读取附件失败: {}", path.display()))?;
        tokio::task::spawn_blocking(move || STANDARD.encode(bytes))
            .await
            .context("附件编码任务失败")
    }

    pub fn max_bytes(&self) -> u64 {
        self.max_bytes
    }
}

fn safe_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        out.push_str("session");
    }
    out
}

fn is_safe_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
}

pub fn detect_mime(bytes: &[u8], path: &Path) -> Option<String> {
    if let Some(kind) = infer::get(bytes) {
        let mime = kind.mime_type().to_string();
        if !mime.is_empty() && mime != "application/octet-stream" {
            return Some(mime);
        }
    }
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())?;
    let mime = match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "svg" => "image/svg+xml",
        "tif" | "tiff" => "image/tiff",
        "ico" => "image/x-icon",
        "pdf" => "application/pdf",
        "txt" | "md" | "rs" | "toml" | "json" | "yaml" | "yml" | "ts" | "tsx" | "js" | "jsx"
        | "css" | "html" | "py" | "go" | "java" | "c" | "h" | "cpp" | "hpp" | "cs" | "sh"
        | "ps1" => "text/plain",
        _ => return None,
    };
    Some(mime.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn saves_and_loads_attachment() {
        let dir = tempfile::tempdir().unwrap();
        let store = AttachmentStore::new(dir.path().to_path_buf()).unwrap();
        let part = store
            .save_bytes("s1", b"hello".to_vec(), "text/plain".to_string(), None)
            .await
            .unwrap();
        let Part::Image { attachment_id, .. } = part else {
            panic!("expected image part");
        };
        let encoded = store.load_base64("s1", &attachment_id).await.unwrap();
        assert_eq!(STANDARD.decode(encoded).unwrap(), b"hello");
    }
}
