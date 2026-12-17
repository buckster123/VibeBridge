//! Safe `0600` per-user credential storage (`~/.config/vibebridge/env`), key discovery,
//! and boomer-proof guided onboarding copy for voice providers.
//!
//! Secrets hygiene invariant (Doctrine #6): raw key values are NEVER printed, logged,
//! or included in `Debug` output — only presence, character length, and source.

use anyhow::{Context, Result};
use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

/// Supported voice backend lane identifiers (`docs/voice-design.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoiceBackendKind {
    /// Cloud default when API key is configured: Google Gemini Live (`BidiGenerateContent` WS).
    GeminiLive,
    /// Cloud alt: xAI Grok Voice Realtime (`wss://api.x.ai/v1/realtime`).
    GrokLive,
    /// Cloud alt: OpenAI Realtime (`wss://api.openai.com/v1/realtime`).
    OpenAiRealtime,
    /// Local Tier A: PipeWire/ALSA + Prosody VAD + Grace Window + local STT/TTS cascade.
    LocalCascade,
    /// Local Tier B: external full-duplex local WS server (PersonaPlex-7B / Kyutai Unmute on ≥16 GB VRAM).
    LocalDuplexWs,
}

impl VoiceBackendKind {
    /// Stable CLI/env identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::GeminiLive => "gemini-live",
            Self::GrokLive => "grok-live",
            Self::OpenAiRealtime => "openai-realtime",
            Self::LocalCascade => "local",
            Self::LocalDuplexWs => "local-duplex-ws",
        }
    }

    /// Friendly display name shown in `vibebridge voice doctor` and the Voice HUD.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::GeminiLive => "Google Gemini Live (Native Audio Duplex)",
            Self::GrokLive => "xAI Grok Voice Realtime (Duplex)",
            Self::OpenAiRealtime => "OpenAI Realtime Voice (Duplex)",
            Self::LocalCascade => "Local PipeWire Smart Cascade (CPU/iGPU)",
            Self::LocalDuplexWs => "Local Full-Duplex STS WebSocket (PersonaPlex/Unmute)",
        }
    }
}

impl fmt::Display for VoiceBackendKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for VoiceBackendKind {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "gemini-live" | "gemini" | "google" => Ok(Self::GeminiLive),
            "grok-live" | "grok" | "xai" => Ok(Self::GrokLive),
            "openai-realtime" | "openai" => Ok(Self::OpenAiRealtime),
            "local" | "local-cascade" | "cascade" => Ok(Self::LocalCascade),
            "local-duplex-ws" | "personaplex" | "moshi" | "unmute" => Ok(Self::LocalDuplexWs),
            other => anyhow::bail!(
                "unknown voice backend '{other}' (expected gemini-live, grok-live, openai-realtime, local, or local-duplex-ws)"
            ),
        }
    }
}

/// Where a discovered secret or endpoint value came from (never carries the value itself).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecretSource {
    ExplicitFlag,
    ProcessEnv,
    ConfigEnvFile,
}

impl fmt::Display for SecretSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ExplicitFlag => f.write_str("cli-flag"),
            Self::ProcessEnv => f.write_str("process-env"),
            Self::ConfigEnvFile => f.write_str("~/.config/vibebridge/env"),
        }
    }
}

/// Redacted secret wrapper guaranteeing secret values never leak into `Debug` logs.
#[derive(Clone, PartialEq, Eq)]
pub struct RedactedSecret {
    value: String,
    pub source: SecretSource,
}

impl RedactedSecret {
    #[must_use]
    pub fn new(value: impl Into<String>, source: SecretSource) -> Self {
        Self {
            value: value.into(),
            source,
        }
    }

    /// Returns the raw key strictly for outbound auth headers / WebSocket handshakes.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.value
    }

    /// Safe metadata summary (`len=39, source=~/.config/vibebridge/env`).
    #[must_use]
    pub fn summary(&self) -> String {
        format!(
            "configured (len={}, source={})",
            self.value.len(),
            self.source
        )
    }
}

impl fmt::Debug for RedactedSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "RedactedSecret(<redacted len={}, source={}>)",
            self.value.len(),
            self.source
        )
    }
}

/// Discovered voice credentials & custom local voice endpoints (strictly redacted).
#[derive(Debug, Clone, Default)]
pub struct VoiceKeyStore {
    pub env_file_path: Option<PathBuf>,
    pub gemini_api_key: Option<RedactedSecret>,
    pub xai_api_key: Option<RedactedSecret>,
    pub openai_api_key: Option<RedactedSecret>,
    pub local_duplex_ws_url: Option<String>,
    pub local_stt_url: Option<String>,
    pub local_tts_url: Option<String>,
}

impl VoiceKeyStore {
    /// Resolves keys from process env and `~/.config/vibebridge/env` (or `config_dir_override`).
    pub fn load(config_dir_override: Option<&Path>) -> Result<Self> {
        let env_path = resolve_env_file_path(config_dir_override)?;
        let file_vars =
            if env_path.is_file() {
                parse_env_file(&std::fs::read_to_string(&env_path).with_context(|| {
                    format!("failed to read VibeBridge env file {:?}", env_path)
                })?)
            } else {
                BTreeMap::new()
            };

        let pick_secret = |keys: &[&str]| -> Option<RedactedSecret> {
            for k in keys {
                if let Ok(v) = std::env::var(k)
                    && !v.trim().is_empty()
                {
                    return Some(RedactedSecret::new(v.trim(), SecretSource::ProcessEnv));
                }
            }
            for k in keys {
                if let Some(v) = file_vars.get(*k)
                    && !v.trim().is_empty()
                {
                    return Some(RedactedSecret::new(v.trim(), SecretSource::ConfigEnvFile));
                }
            }
            None
        };

        let pick_plain = |key: &str| -> Option<String> {
            if let Ok(v) = std::env::var(key)
                && !v.trim().is_empty()
            {
                return Some(v.trim().to_string());
            }
            file_vars
                .get(key)
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };

        Ok(Self {
            env_file_path: Some(env_path),
            gemini_api_key: pick_secret(&["VIBEBRIDGE_GEMINI_API_KEY", "GEMINI_API_KEY"]),
            xai_api_key: pick_secret(&["VIBEBRIDGE_XAI_API_KEY", "XAI_API_KEY"]),
            openai_api_key: pick_secret(&["VIBEBRIDGE_OPENAI_API_KEY", "OPENAI_API_KEY"]),
            local_duplex_ws_url: pick_plain("VIBEBRIDGE_LOCAL_VOICE_WS"),
            local_stt_url: pick_plain("VIBEBRIDGE_STT_URL").or_else(|| pick_plain("APEX_STT_URL")),
            local_tts_url: pick_plain("VIBEBRIDGE_TTS_URL").or_else(|| pick_plain("APEX_TTS_URL")),
        })
    }

    /// Returns the preferred cloud API lane if any cloud voice key is present (Google Gemini default!).
    #[must_use]
    pub fn preferred_cloud_backend(&self) -> Option<VoiceBackendKind> {
        if self.gemini_api_key.is_some() {
            Some(VoiceBackendKind::GeminiLive)
        } else if self.xai_api_key.is_some() {
            Some(VoiceBackendKind::GrokLive)
        } else if self.openai_api_key.is_some() {
            Some(VoiceBackendKind::OpenAiRealtime)
        } else {
            None
        }
    }
}

/// Resolves the per-user VibeBridge credentials file (`env`):
/// - Explicit `config_dir_override` or `VIBEBRIDGE_CONFIG_DIR`
/// - Windows: `%APPDATA%\vibebridge\env` -> `%USERPROFILE%\.config\vibebridge\env`
/// - Linux/macOS: `${XDG_CONFIG_HOME:-$HOME/.config}/vibebridge/env`
pub fn resolve_env_file_path(config_dir_override: Option<&Path>) -> Result<PathBuf> {
    if let Some(dir) = config_dir_override {
        return Ok(dir.join("env"));
    }
    if let Ok(explicit) = std::env::var("VIBEBRIDGE_CONFIG_DIR")
        && !explicit.trim().is_empty()
    {
        return Ok(PathBuf::from(explicit).join("env"));
    }

    #[cfg(windows)]
    {
        if let Ok(appdata) = std::env::var("APPDATA")
            && !appdata.trim().is_empty()
        {
            return Ok(PathBuf::from(appdata).join("vibebridge").join("env"));
        }
        if let Ok(profile) = std::env::var("USERPROFILE")
            && !profile.trim().is_empty()
        {
            return Ok(PathBuf::from(profile)
                .join(".config")
                .join("vibebridge")
                .join("env"));
        }
        anyhow::bail!(
            "could not determine VibeBridge config dir (set VIBEBRIDGE_CONFIG_DIR, APPDATA, or USERPROFILE)"
        )
    }

    #[cfg(not(windows))]
    {
        if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME")
            && !xdg.trim().is_empty()
        {
            return Ok(PathBuf::from(xdg).join("vibebridge").join("env"));
        }
        if let Ok(home) = std::env::var("HOME")
            && !home.trim().is_empty()
        {
            return Ok(PathBuf::from(home)
                .join(".config")
                .join("vibebridge")
                .join("env"));
        }
        anyhow::bail!(
            "could not determine VibeBridge config dir (set VIBEBRIDGE_CONFIG_DIR or HOME)"
        )
    }
}

/// Parses plain `KEY=VALUE` lines (ignoring comments, blank lines, and optional `export ` prefix).
#[must_use]
pub fn parse_env_file(raw: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let body = trimmed.strip_prefix("export ").unwrap_or(trimmed).trim();
        let Some((k, v)) = body.split_once('=') else {
            continue;
        };
        let key = k.trim();
        if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            continue;
        }
        let val = v.trim();
        let unquoted = if (val.starts_with('"') && val.ends_with('"') && val.len() >= 2)
            || (val.starts_with('\'') && val.ends_with('\'') && val.len() >= 2)
        {
            &val[1..val.len() - 1]
        } else {
            val
        };
        map.insert(key.to_string(), unquoted.to_string());
    }
    map
}

/// Atomically upserts one key into `~/.config/vibebridge/env` with strict `0600` Unix permissions,
/// preserving all existing keys without ever printing secret values.
pub fn save_env_key(config_dir_override: Option<&Path>, key: &str, value: &str) -> Result<PathBuf> {
    let clean_key = key.trim();
    let clean_val = value.trim();
    anyhow::ensure!(
        !clean_key.is_empty()
            && clean_key
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'),
        "env key must be uppercase ASCII alphanumeric/underscore"
    );
    anyhow::ensure!(
        !clean_val.contains('\n') && !clean_val.contains('\r'),
        "env value cannot contain newlines"
    );

    let env_path = resolve_env_file_path(config_dir_override)?;
    if let Some(parent) = env_path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("failed to create config dir {:?}", parent))?;
        set_dir_permissions_0700(parent)?;
    }

    let mut existing = if env_path.is_file() {
        parse_env_file(&std::fs::read_to_string(&env_path)?)
    } else {
        BTreeMap::new()
    };

    if clean_val.is_empty() {
        existing.remove(clean_key);
    } else {
        existing.insert(clean_key.to_string(), clean_val.to_string());
    }

    let mut content = String::from(
        "# VibeBridge per-user voice & provider credentials (chmod 0600 — never commit to Git)\n",
    );
    for (k, v) in &existing {
        content.push_str(&format!("{k}={v}\n"));
    }

    let tmp_path = env_path.with_extension("tmp");
    write_secret_file_0600(&tmp_path, &content)?;
    std::fs::rename(&tmp_path, &env_path)
        .with_context(|| format!("failed to atomically replace {:?}", env_path))?;
    Ok(env_path)
}

#[cfg(unix)]
fn set_dir_permissions_0700(dir: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
        .with_context(|| format!("failed to chmod 0700 {:?}", dir))
}

#[cfg(not(unix))]
fn set_dir_permissions_0700(_dir: &Path) -> Result<()> {
    Ok(())
}

#[cfg(unix)]
fn write_secret_file_0600(path: &Path, content: &str) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .with_context(|| format!("failed to create 0600 file {:?}", path))?;
    file.write_all(content.as_bytes())?;
    file.sync_all()?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(())
}

#[cfg(not(unix))]
fn write_secret_file_0600(path: &Path, content: &str) -> Result<()> {
    std::fs::write(path, content).with_context(|| format!("failed to write {:?}", path))
}

/// Plain-English onboarding guide for newcomers setting up voice for the first time.
#[must_use]
pub fn newcomer_onboarding_guide() -> &'static str {
    r#"Getting Voice Running in 60 Seconds (Boomer-Proof Guide):

  Option A — Google Gemini Live (Recommended Default: fastest barge-in, zero GPU needed)
    1. Open https://aistudio.google.com/apikey and sign in with your Google account
       (free starter tier + credits included with most Google AI plans).
    2. Click "Create API Key" and copy it.
    3. Run:  vibebridge voice setup --gemini
       (stores the key privately in ~/.config/vibebridge/env with chmod 0600).

  Option B — xAI Grok Voice Realtime (Alternative cloud duplex)
    1. Open https://console.x.ai -> API Keys -> Create key.
    2. Run:  vibebridge voice setup --xai

  Option C — 100% Local Free Voice (CPU/iGPU laptop — zero cloud keys)
    1. Audio I/O uses native CoreAudio (macOS), WASAPI (Windows), or PipeWire/ALSA (Linux).
    2. Start a local STT endpoint (e.g. `apex-stt` on :8771 or install `whisper-cpp`)
       and optional local TTS (`apex-tts` Kokoro on :8770, `pocket-tts`, or `espeak-ng`).
    3. Run:  vibebridge voice start --voice-backend local -- agy acp
"#
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn redacted_secret_never_leaks_in_debug() {
        let sec = RedactedSecret::new("AIzaSySuperSecret12345", SecretSource::ConfigEnvFile);
        let dbg = format!("{sec:?}");
        assert!(!dbg.contains("AIzaSySuperSecret"));
        assert!(dbg.contains("len=22"));
    }

    #[test]
    fn save_and_load_env_file_enforces_0600_and_preserves_other_keys() {
        let tmp = TempDir::new().unwrap();
        let path = save_env_key(Some(tmp.path()), "GEMINI_API_KEY", "test-gem-key-999").unwrap();
        save_env_key(Some(tmp.path()), "XAI_API_KEY", "test-xai-key-777").unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "env file MUST be chmod 0600");
        }

        let parsed = parse_env_file(&std::fs::read_to_string(&path).unwrap());
        assert_eq!(
            parsed.get("GEMINI_API_KEY").map(String::as_str),
            Some("test-gem-key-999")
        );
        assert_eq!(
            parsed.get("XAI_API_KEY").map(String::as_str),
            Some("test-xai-key-777")
        );
    }

    #[test]
    fn voice_backend_kind_round_trips() {
        for kind in [
            VoiceBackendKind::GeminiLive,
            VoiceBackendKind::GrokLive,
            VoiceBackendKind::OpenAiRealtime,
            VoiceBackendKind::LocalCascade,
            VoiceBackendKind::LocalDuplexWs,
        ] {
            assert_eq!(kind.as_str().parse::<VoiceBackendKind>().unwrap(), kind);
        }
    }
}
