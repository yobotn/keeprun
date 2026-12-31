use anyhow::{bail, Context, Result};
use std::path::Path;

/// A token as `load_or_create` writes it. Anything else, such as the empty file an interrupted
/// write leaves, must never be compared with what a caller sends: "" would equal "".
fn valid(t: &str) -> bool {
    t.len() == 64 && t.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Read the API token. Fails with a clear message when the agent has not created it yet.
pub fn read(path: &Path) -> Result<String> {
    let t = std::fs::read_to_string(path).with_context(|| {
        format!(
            "Cannot read the agent token at {}. Start the agent first, or run as a user that can read this file.",
            path.display()
        )
    })?;
    let t = t.trim();
    if !valid(t) {
        bail!(
            "The agent token at {} is damaged. Restart the agent: it writes a new one.",
            path.display()
        );
    }
    Ok(t.to_string())
}

/// Read the token, or create a new random one when there is no valid one. The second value
/// says whether it was created, and so has the access list of its folder.
pub fn load_or_create(path: &Path) -> Result<(String, bool)> {
    if path.is_file() {
        let text =
            std::fs::read(path).with_context(|| format!("Cannot read {}", path.display()))?;
        let text = String::from_utf8_lossy(&text);
        if valid(text.trim()) {
            return Ok((text.trim().to_string(), false));
        }
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("Cannot create {}", dir.display()))?;
    }
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| anyhow::anyhow!("Cannot generate a token: {e}"))?;
    let token: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    // Written beside and renamed, so a write cut short never leaves half a token.
    let part = path.with_extension("token.new");
    std::fs::write(&part, &token)
        .and_then(|_| std::fs::rename(&part, path))
        .with_context(|| format!("Cannot write {}", path.display()))?;
    Ok((token, true))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_or_damaged_token_is_replaced() {
        let dir = std::env::temp_dir().join(format!("keeprun-token-{}", std::process::id()));
        let path = dir.join("agent.token");
        let (first, created) = load_or_create(&path).unwrap();
        assert!(created && valid(&first));
        assert_eq!(load_or_create(&path).unwrap(), (first.clone(), false));
        for damaged in ["", "  \n", "abc", &first[..40]] {
            std::fs::write(&path, damaged).unwrap();
            assert!(read(&path).is_err());
            let (new, created) = load_or_create(&path).unwrap();
            assert!(created && valid(&new) && new != first);
            assert_eq!(read(&path).unwrap(), new);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
