//! Local-only desktop conversation history.
//!
//! Chat transcripts are stored under the current user's application-data
//! directory. This module has no network client and never syncs data.

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

const MAX_HISTORY_BYTES: u64 = 4 * 1024 * 1024;
const MAX_MESSAGES: usize = 500;
const MAX_MESSAGE_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MessageRole {
    User,
    Assistant,
    Workspace,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ChatMessage {
    pub role: MessageRole,
    pub content: String,
}

pub(crate) fn load() -> Result<Vec<ChatMessage>, String> {
    let path = history_path()?;
    let mut file = match OpenOptions::new().read(true).open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(_) => return Err("Local chat history could not be opened.".to_owned()),
    };
    let metadata = file.metadata().map_err(|_| "Local chat history metadata is unavailable.")?;
    if !metadata.is_file() || metadata.len() > MAX_HISTORY_BYTES {
        return Err("Local chat history is not a regular file or exceeds its size limit.".to_owned());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.nlink() > 1 || metadata.mode() & 0o077 != 0 {
            return Err("Local chat history permissions are too broad.".to_owned());
        }
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(MAX_HISTORY_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "Local chat history could not be read.")?;
    if bytes.len() as u64 > MAX_HISTORY_BYTES {
        return Err("Local chat history exceeds its size limit.".to_owned());
    }
    let messages: Vec<ChatMessage> = serde_json::from_slice(&bytes)
        .map_err(|_| "Local chat history is invalid; it was not overwritten.".to_owned())?;
    validate(&messages)?;
    Ok(messages)
}

pub(crate) fn save(messages: &[ChatMessage]) -> Result<(), String> {
    validate(messages)?;
    let path = history_path()?;
    let parent = path.parent().ok_or_else(|| "Local history path is invalid.".to_owned())?;
    fs::create_dir_all(parent).map_err(|_| "Local chat history directory is unavailable.")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(parent, fs::Permissions::from_mode(0o700))
            .map_err(|_| "Local chat history directory permissions could not be secured.")?;
    }

    let serialized = serde_json::to_vec(messages)
        .map_err(|_| "Local chat history could not be serialized.")?;
    if serialized.len() as u64 > MAX_HISTORY_BYTES {
        return Err("Local chat history exceeds its size limit.".to_owned());
    }
    let temporary = path.with_extension("json.tmp");
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = options.open(&temporary)
        .map_err(|_| "Local chat history temporary file could not be created.")?;
    file.write_all(&serialized)
        .and_then(|()| file.sync_all())
        .map_err(|_| "Local chat history could not be written safely.")?;
    drop(file);
    fs::rename(&temporary, &path)
        .map_err(|_| "Local chat history could not be committed atomically.")?;
    Ok(())
}

fn validate(messages: &[ChatMessage]) -> Result<(), String> {
    if messages.len() > MAX_MESSAGES
        || messages.iter().any(|message| {
            message.content.len() > MAX_MESSAGE_BYTES
                || message.content.chars().any(|character| character == '\0')
        })
    {
        return Err("Local chat history contains too many or oversized messages.".to_owned());
    }
    Ok(())
}

fn history_path() -> Result<PathBuf, String> {
    #[cfg(target_os = "macos")]
    let base = std::env::var_os("HOME")
        .map(PathBuf::from)
        .map(|home| home.join("Library").join("Application Support"))
        .ok_or_else(|| "The local application-data directory is unavailable.".to_owned())?;

    #[cfg(target_os = "windows")]
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .ok_or_else(|| "The local application-data directory is unavailable.".to_owned())?;

    #[cfg(target_os = "linux")]
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| Path::new(&home).join(".local/share")))
        .ok_or_else(|| "The local application-data directory is unavailable.".to_owned())?;

    Ok(base.join("DANAI").join("chat-history.json"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_message_count_and_size() {
        let oversized = ChatMessage {
            role: MessageRole::User,
            content: "x".repeat(MAX_MESSAGE_BYTES + 1),
        };
        assert!(validate(&[oversized]).is_err());
        let too_many = vec![
            ChatMessage { role: MessageRole::User, content: "x".to_owned() };
            MAX_MESSAGES + 1
        ];
        assert!(validate(&too_many).is_err());
    }

    #[test]
    fn serializes_only_local_chat_message_fields() {
        let messages = vec![ChatMessage {
            role: MessageRole::Assistant,
            content: "local answer".to_owned(),
        }];
        let encoded = serde_json::to_string(&messages).expect("serialize");
        assert!(encoded.contains("local answer"));
        assert!(!encoded.contains("https://"));
    }
}
