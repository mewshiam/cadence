//! Role-based permissions.
//!
//! Default roles follow the specification: Administrator, Moderator, DJ and Listener.
//! Additional roles can be created and mapped to TeamSpeak server groups or unique ids.

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// A single capability. Keep the list ordered and stable; it is stored by name in SQLite.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Permission {
    /// Start and stop the TeamSpeak connection (dashboard only).
    ControlBot,
    /// Play, pause, resume, stop, seek, volume.
    ControlPlayback,
    /// Skip the current track.
    SkipTrack,
    /// Jump back to the previous track.
    PreviousTrack,
    /// Vote for skipping the current track.
    VoteSkip,
    /// Change repeat and shuffle mode.
    ControlQueueMode,
    /// Add tracks to the queue (`!play`, search, pick).
    RequestMusic,
    /// Remove, move and clear queue entries.
    ManageQueue,
    /// Play a track immediately, in front of the queue (`!playnext`).
    PlayNext,
    /// Create, edit, delete and load playlists.
    ManagePlaylists,
    /// Load playlists into the queue.
    LoadPlaylists,
    /// Start and stop radio playback.
    ControlRadio,
    /// Manage radio station presets.
    ManageRadio,
    /// Play soundboard clips.
    UseSoundboard,
    /// Manage soundboard clips.
    ManageSoundboard,
    /// Use text-to-speech.
    UseTts,
    /// View the current queue, history and statistics.
    ViewQueue,
    /// Change TeamSpeak, audio, provider, proxy and automation settings.
    ManageSettings,
    /// Manage provider enablement and priorities.
    ManageProviders,
    /// Change proxy settings and run proxy diagnostics.
    ManageProxy,
    /// Create and edit dashboard users and roles.
    ManageUsers,
    /// Install, remove, start and stop the Windows service.
    ManageService,
    /// Download and restore backups.
    ManageBackups,
    /// Read logs and monitoring data.
    ViewLogs,
    /// Send chat messages as the bot.
    SendMessages,
    /// Create roles and map them to TeamSpeak server groups or unique ids.
    ManageRoles,
}

impl Permission {
    pub const ALL: [Permission; 26] = [
        Permission::ControlBot,
        Permission::ControlPlayback,
        Permission::SkipTrack,
        Permission::PreviousTrack,
        Permission::VoteSkip,
        Permission::ControlQueueMode,
        Permission::RequestMusic,
        Permission::ManageQueue,
        Permission::PlayNext,
        Permission::ManagePlaylists,
        Permission::LoadPlaylists,
        Permission::ControlRadio,
        Permission::ManageRadio,
        Permission::UseSoundboard,
        Permission::ManageSoundboard,
        Permission::UseTts,
        Permission::ViewQueue,
        Permission::ManageSettings,
        Permission::ManageProviders,
        Permission::ManageProxy,
        Permission::ManageUsers,
        Permission::ManageService,
        Permission::ManageBackups,
        Permission::ViewLogs,
        Permission::SendMessages,
        Permission::ManageRoles,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Permission::ControlBot => "control_bot",
            Permission::ControlPlayback => "control_playback",
            Permission::SkipTrack => "skip_track",
            Permission::PreviousTrack => "previous_track",
            Permission::VoteSkip => "vote_skip",
            Permission::ControlQueueMode => "control_queue_mode",
            Permission::RequestMusic => "request_music",
            Permission::ManageQueue => "manage_queue",
            Permission::PlayNext => "play_next",
            Permission::ManagePlaylists => "manage_playlists",
            Permission::LoadPlaylists => "load_playlists",
            Permission::ControlRadio => "control_radio",
            Permission::ManageRadio => "manage_radio",
            Permission::UseSoundboard => "use_soundboard",
            Permission::ManageSoundboard => "manage_soundboard",
            Permission::UseTts => "use_tts",
            Permission::ViewQueue => "view_queue",
            Permission::ManageSettings => "manage_settings",
            Permission::ManageProviders => "manage_providers",
            Permission::ManageProxy => "manage_proxy",
            Permission::ManageUsers => "manage_users",
            Permission::ManageService => "manage_service",
            Permission::ManageBackups => "manage_backups",
            Permission::ViewLogs => "view_logs",
            Permission::SendMessages => "send_messages",
            Permission::ManageRoles => "manage_roles",
        }
    }

    pub fn parse(s: &str) -> Option<Permission> {
        Permission::ALL.iter().copied().find(|p| p.as_str() == s)
    }

    /// Short description for the dashboard's role editor.
    pub fn description(self) -> &'static str {
        match self {
            Permission::ControlBot => "Start, stop and restart the TeamSpeak connection",
            Permission::ControlPlayback => "Play, pause, resume, stop, seek and change the volume",
            Permission::SkipTrack => "Skip the current track",
            Permission::PreviousTrack => "Jump back to the previous track",
            Permission::VoteSkip => "Vote for skipping the current track",
            Permission::ControlQueueMode => "Change repeat and shuffle mode",
            Permission::RequestMusic => "Add tracks to the queue",
            Permission::ManageQueue => "Remove, move and clear queue entries",
            Permission::PlayNext => "Play a track immediately",
            Permission::ManagePlaylists => "Create, edit and delete playlists",
            Permission::LoadPlaylists => "Load playlists into the queue",
            Permission::ControlRadio => "Start and stop radio playback",
            Permission::ManageRadio => "Manage radio station presets",
            Permission::UseSoundboard => "Play soundboard clips",
            Permission::ManageSoundboard => "Upload and delete soundboard clips",
            Permission::UseTts => "Send text-to-speech messages",
            Permission::ViewQueue => "View the queue, history and statistics",
            Permission::ManageSettings => "Change TeamSpeak, audio and automation settings",
            Permission::ManageProviders => "Enable providers and change their priority",
            Permission::ManageProxy => "Change proxy settings and run diagnostics",
            Permission::ManageUsers => "Create and edit dashboard users",
            Permission::ManageService => "Install, remove, start and stop the Windows service",
            Permission::ManageBackups => "Create, download and restore backups",
            Permission::ViewLogs => "Read logs and monitoring data",
            Permission::SendMessages => "Send chat messages as the bot",
            Permission::ManageRoles => "Create roles and map them to TeamSpeak groups",
        }
    }
}

/// A set of permissions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct PermissionSet(pub BTreeSet<Permission>);

impl PermissionSet {
    pub fn all() -> Self {
        PermissionSet(Permission::ALL.iter().copied().collect())
    }

    pub fn none() -> Self {
        PermissionSet(BTreeSet::new())
    }

    pub fn from_names<S: AsRef<str>>(names: &[S]) -> Self {
        PermissionSet(
            names
                .iter()
                .filter_map(|n| Permission::parse(n.as_ref()))
                .collect(),
        )
    }

    pub fn names(&self) -> Vec<&'static str> {
        self.0.iter().map(|p| p.as_str()).collect()
    }

    pub fn contains(&self, p: Permission) -> bool {
        self.0.contains(&p)
    }

    pub fn insert(&mut self, p: Permission) {
        self.0.insert(p);
    }

    pub fn remove(&mut self, p: Permission) {
        self.0.remove(&p);
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// A role maps a set of permissions to dashboard users, TeamSpeak server groups and
/// TeamSpeak unique ids.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Role {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub permissions: PermissionSet,
    /// TeamSpeak server group ids that receive this role.
    #[serde(default)]
    pub ts_server_groups: Vec<u64>,
    /// TeamSpeak unique ids that receive this role.
    #[serde(default)]
    pub ts_unique_ids: Vec<String>,
    /// Built-in roles cannot be deleted but their permissions may be changed.
    #[serde(default)]
    pub built_in: bool,
    /// This role is assigned to TeamSpeak users that match no other role.
    #[serde(default)]
    pub default_for_unknown: bool,
}

pub const ROLE_ADMIN: &str = "administrator";
pub const ROLE_MODERATOR: &str = "moderator";
pub const ROLE_DJ: &str = "dj";
pub const ROLE_LISTENER: &str = "listener";

impl Role {
    fn built_in(id: &str, name: &str, description: &str, permissions: &[Permission]) -> Role {
        Role {
            id: id.to_string(),
            name: name.to_string(),
            description: description.to_string(),
            permissions: PermissionSet(permissions.iter().copied().collect()),
            ts_server_groups: Vec::new(),
            ts_unique_ids: Vec::new(),
            built_in: true,
            default_for_unknown: false,
        }
    }

    /// Administrator: complete access.
    pub fn administrator() -> Role {
        Role::built_in(
            ROLE_ADMIN,
            "Administrator",
            "Complete access to everything.",
            &Permission::ALL,
        )
    }

    /// Moderator: queue management, removal, skipping, playlists.
    pub fn moderator() -> Role {
        Role::built_in(
            ROLE_MODERATOR,
            "Moderator",
            "Queue management, skipping and playlists.",
            &[
                Permission::ControlPlayback,
                Permission::SkipTrack,
                Permission::PreviousTrack,
                Permission::ControlQueueMode,
                Permission::RequestMusic,
                Permission::ManageQueue,
                Permission::PlayNext,
                Permission::ManagePlaylists,
                Permission::LoadPlaylists,
                Permission::ControlRadio,
                Permission::ViewQueue,
                Permission::UseSoundboard,
                Permission::UseTts,
            ],
        )
    }

    /// DJ: music requests, playback controls, playlist access.
    pub fn dj() -> Role {
        Role::built_in(
            ROLE_DJ,
            "DJ",
            "Music requests, playback controls and playlist access.",
            &[
                Permission::ControlPlayback,
                Permission::SkipTrack,
                Permission::PreviousTrack,
                Permission::ControlQueueMode,
                Permission::RequestMusic,
                Permission::PlayNext,
                Permission::LoadPlaylists,
                Permission::ControlRadio,
                Permission::ViewQueue,
                Permission::UseSoundboard,
                Permission::UseTts,
            ],
        )
    }

    /// Listener: request tracks, view the queue and the current song.
    pub fn listener() -> Role {
        Role {
            default_for_unknown: true,
            ..Role::built_in(
                ROLE_LISTENER,
                "Listener",
                "Request tracks, view the queue and the current song.",
                &[
                    Permission::RequestMusic,
                    Permission::ViewQueue,
                    Permission::VoteSkip,
                ],
            )
        }
    }

    /// The four roles created in a fresh database.
    pub fn built_ins() -> Vec<Role> {
        vec![
            Role::administrator(),
            Role::moderator(),
            Role::dj(),
            Role::listener(),
        ]
    }
}

/// A dashboard account.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UserAccount {
    pub id: i64,
    pub username: String,
    /// Argon2id PHC string; never serialised to clients.
    #[serde(skip_serializing)]
    pub password_hash: String,
    pub role_id: String,
    #[serde(default)]
    pub enabled: bool,
    pub created_at: chrono::DateTime<chrono::Utc>,
    #[serde(default)]
    pub last_login_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// Identity used for permission checks; either a dashboard session or a TeamSpeak client.
#[derive(Debug, Clone, PartialEq)]
pub struct Actor {
    /// Dashboard user name or TeamSpeak nickname.
    pub name: String,
    /// TeamSpeak unique id (`uid_base64`), if the actor is a TeamSpeak client.
    pub ts_unique_id: Option<String>,
    /// TeamSpeak client id on the current connection, if any.
    pub ts_client_id: Option<u16>,
    /// TeamSpeak server group ids of the client.
    pub ts_server_groups: Vec<u64>,
    /// True when the actor is an authenticated dashboard session.
    pub is_dashboard: bool,
    pub permissions: PermissionSet,
    /// Administrator flag (dashboard administrator account).
    pub is_admin: bool,
}

impl Actor {
    /// A dashboard user with a role.
    pub fn dashboard(user: &UserAccount, role: &Role) -> Actor {
        Actor {
            name: user.username.clone(),
            ts_unique_id: None,
            ts_client_id: None,
            ts_server_groups: Vec::new(),
            is_dashboard: true,
            permissions: role.permissions.clone(),
            is_admin: role.id == ROLE_ADMIN,
        }
    }

    /// A TeamSpeak client; the union of all roles matching its groups/uid, or the default role.
    pub fn teamspeak(
        name: &str,
        unique_id: &str,
        client_id: u16,
        server_groups: Vec<u64>,
        roles: &[Role],
    ) -> Actor {
        let mut permissions = PermissionSet::none();
        let mut matched = false;
        let mut is_admin = false;
        for role in roles {
            if role
                .ts_server_groups
                .iter()
                .any(|g| server_groups.contains(g))
                || role.ts_unique_ids.iter().any(|u| u == unique_id)
            {
                matched = true;
                permissions.0.extend(role.permissions.0.iter().copied());
                is_admin |= role.id == ROLE_ADMIN;
            }
        }
        if !matched {
            if let Some(default_role) = roles.iter().find(|r| r.default_for_unknown) {
                permissions = default_role.permissions.clone();
            }
        }
        Actor {
            name: name.to_string(),
            ts_unique_id: Some(unique_id.to_string()),
            ts_client_id: Some(client_id),
            ts_server_groups: server_groups,
            is_dashboard: false,
            permissions,
            is_admin,
        }
    }

    /// Internal actions (automation, radio Auto-DJ, system) run with every permission.
    pub fn system() -> Actor {
        Actor {
            name: "system".to_string(),
            ts_unique_id: None,
            ts_client_id: None,
            ts_server_groups: Vec::new(),
            is_dashboard: true,
            permissions: PermissionSet::all(),
            is_admin: true,
        }
    }

    pub fn anonymous() -> Actor {
        Actor {
            name: String::new(),
            ts_unique_id: None,
            ts_client_id: None,
            ts_server_groups: Vec::new(),
            is_dashboard: false,
            permissions: PermissionSet::none(),
            is_admin: false,
        }
    }

    pub fn can(&self, p: Permission) -> bool {
        self.permissions.contains(p)
    }

    pub fn require(&self, p: Permission) -> Result<(), crate::error::Error> {
        if self.can(p) {
            Ok(())
        } else {
            Err(crate::error::Error::PermissionDenied(format!(
                "`{}` requires the `{}` permission",
                self.name,
                p.as_str()
            )))
        }
    }

    pub fn label(&self) -> String {
        if self.name.is_empty() {
            "unknown".to_string()
        } else {
            self.name.clone()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn built_in_roles_match_spec() {
        let admin = Role::administrator();
        assert!(admin.permissions.contains(Permission::ManageService));
        assert!(admin.permissions.contains(Permission::ManageProxy));
        let moderator = Role::moderator();
        assert!(moderator.permissions.contains(Permission::ManageQueue));
        assert!(moderator.permissions.contains(Permission::SkipTrack));
        assert!(moderator.permissions.contains(Permission::ManagePlaylists));
        assert!(!moderator.permissions.contains(Permission::ManageSettings));
        let dj = Role::dj();
        assert!(dj.permissions.contains(Permission::RequestMusic));
        assert!(dj.permissions.contains(Permission::ControlPlayback));
        assert!(dj.permissions.contains(Permission::LoadPlaylists));
        assert!(!dj.permissions.contains(Permission::ManageQueue));
        let listener = Role::listener();
        assert!(listener.permissions.contains(Permission::RequestMusic));
        assert!(listener.permissions.contains(Permission::ViewQueue));
        assert_eq!(listener.permissions.0.len(), 3);
    }

    #[test]
    fn teamspeak_actor_unions_matching_roles() {
        let mut roles = Role::built_ins();
        roles.push(Role {
            id: "vip".into(),
            name: "VIP".into(),
            description: String::new(),
            permissions: PermissionSet::from_names(&["skip_track", "play_next"]),
            ts_server_groups: vec![7, 9],
            ts_unique_ids: vec!["abc".into()],
            built_in: false,
            default_for_unknown: false,
        });
        let actor = Actor::teamspeak("Bob", "uid1", 3, vec![9], &roles);
        assert!(actor.can(Permission::SkipTrack));
        assert!(actor.can(Permission::PlayNext));
        assert!(!actor.can(Permission::ControlPlayback));
        let unknown = Actor::teamspeak("Eve", "uid2", 4, vec![], &roles);
        assert!(unknown.can(Permission::RequestMusic));
        assert!(!unknown.can(Permission::SkipTrack));
    }

    #[test]
    fn permission_names_round_trip() {
        for p in Permission::ALL {
            assert_eq!(Permission::parse(p.as_str()), Some(p));
        }
        let set = PermissionSet::from_names(&["view_queue", "bogus", "skip_track"]);
        assert_eq!(set.names(), vec!["skip_track", "view_queue"]);
    }
}
