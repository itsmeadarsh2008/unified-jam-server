//! Frame/action names and the join-request validator.

use serde::Deserialize;

pub const FRAME_WELCOME: &str = "welcome";
pub const FRAME_STATE: &str = "state";
pub const FRAME_QUEUE: &str = "queue";
pub const FRAME_MEMBERS: &str = "members";
pub const FRAME_PONG: &str = "pong";
pub const FRAME_ERROR: &str = "error";
pub const FRAME_BYE: &str = "bye";
pub const FRAME_ACTIVITY: &str = "activity";

pub const FRAME_PING: &str = "ping";
pub const FRAME_CONTROL: &str = "control";
pub const FRAME_SYNC: &str = "sync";
pub const FRAME_SYNC_QUEUE: &str = "syncQueue";
pub const FRAME_REPORT: &str = "report";

pub const ACTION_PLAY: &str = "play";
pub const ACTION_PAUSE: &str = "pause";
pub const ACTION_SEEK: &str = "seek";
pub const ACTION_SET_TRACK: &str = "setTrack";
pub const ACTION_SET_QUEUE: &str = "setQueue";
pub const ACTION_QUEUE_ADD: &str = "queueAdd";
pub const ACTION_QUEUE_REMOVE: &str = "queueRemove";
pub const ACTION_QUEUE_CLEAR: &str = "queueClear";
pub const ACTION_QUEUE_MOVE: &str = "queueMove";
pub const ACTION_NEXT: &str = "next";
pub const ACTION_PREVIOUS: &str = "previous";
pub const ACTION_KICK: &str = "kick";
pub const ACTION_SET_MAX_MEMBERS: &str = "setMaxMembers";
pub const ACTION_SET_AUTOPLAY: &str = "setAutoplay";
pub const ACTION_SET_HOST_ONLY_CONTROL: &str = "setHostOnlyControl";

/// Browsers cannot set an Authorization header on a WebSocket handshake, so
/// the web player offers its token as a subprotocol instead. The server
/// answers with the bare protocol name and never echoes the token.
pub const SOCKET_PROTOCOL: &str = "bitchord.v1";
pub const SOCKET_TOKEN_PREFIX: &str = "bitchord.token.";

/// Actions the party's `hostOnlyControl` setting restricts to the host.
pub fn is_control_action(action: &str) -> bool {
    matches!(
        action,
        ACTION_PLAY
            | ACTION_PAUSE
            | ACTION_SEEK
            | ACTION_SET_TRACK
            | ACTION_SET_QUEUE
            | ACTION_QUEUE_ADD
            | ACTION_QUEUE_REMOVE
            | ACTION_QUEUE_CLEAR
            | ACTION_QUEUE_MOVE
            | ACTION_NEXT
            | ACTION_PREVIOUS
            | ACTION_SET_AUTOPLAY
    )
}

/// Identity submitted when creating or joining a party.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JoinRequest {
    #[serde(default)]
    pub user_id: String,
    #[serde(default)]
    pub device_id: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub avatar_url: Option<String>,
    #[serde(default)]
    pub max_members: Option<i64>,
    #[serde(default)]
    pub autoplay_enabled: Option<bool>,
}

impl JoinRequest {
    /// Validate and normalise in place. The messages are part of the wire
    /// contract the Android client relies on.
    pub fn validate(&mut self) -> Result<(), String> {
        self.user_id = self.user_id.trim().to_string();
        if self.user_id.is_empty() || self.user_id.len() > 128 {
            return Err("userId must be between 1 and 128 characters".into());
        }

        self.device_id = self.device_id.trim().to_string();
        if self.device_id.is_empty() || self.device_id.len() > 128 {
            return Err("deviceId must be between 1 and 128 characters".into());
        }

        self.display_name = self.display_name.trim().to_string();
        if self.display_name.is_empty() || self.display_name.len() > 80 {
            return Err("displayName must be between 1 and 80 characters".into());
        }

        if let Some(raw) = self.avatar_url.take() {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                self.avatar_url = None;
            } else if trimmed.len() > 1000 {
                return Err("avatarUrl must not exceed 1000 characters".into());
            } else if !trimmed.starts_with("http://") && !trimmed.starts_with("https://") {
                return Err("avatarUrl must be an http(s) URL".into());
            } else {
                self.avatar_url = Some(trimmed.to_string());
            }
        }

        if let Some(n) = self.max_members {
            if !(2..=10).contains(&n) {
                return Err("maxMembers must be between 2 and 10".into());
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn join_request_validation() {
        let mut req = JoinRequest {
            user_id: " u ".into(),
            device_id: " d ".into(),
            display_name: " name ".into(),
            ..Default::default()
        };
        req.validate().unwrap();
        assert_eq!(req.user_id, "u");
        assert_eq!(req.device_id, "d");
        assert_eq!(req.display_name, "name");

        let mut bad = JoinRequest::default();
        assert!(bad.validate().is_err());

        let mut avatar = JoinRequest {
            user_id: "u".into(),
            device_id: "d".into(),
            display_name: "n".into(),
            avatar_url: Some("ftp://nope".into()),
            ..Default::default()
        };
        assert!(avatar.validate().is_err());
        avatar.avatar_url = Some("   ".into());
        avatar.validate().unwrap();
        assert!(avatar.avatar_url.is_none());
    }
}
