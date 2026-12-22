//! Data model for `project.json`, `scene.json`, materials, effects,
//! particle systems, puppet rigs, and Steam library resolution.

pub mod config;
pub mod flex;
pub mod jsonc;
pub mod library;
#[cfg(target_os = "linux")]
pub mod linux_paths;
pub mod material;
pub mod music;
pub mod particle;
pub mod project;
pub mod scene;
pub mod steam;
pub mod stream;
pub mod youtube;

pub use config::{
    AppRule, AppRuleAction, AppSettings, MonitorWallpaperAssignment, MusicWallpaperConfig,
    NamedPlaylist, SETTINGS_SCHEMA_VERSION, ScreensaverConfig, WallpaperAudioOverride,
    WallpaperDisplayOverride, normalize_wallpaper_key,
};
pub use library::{
    LibraryScanResult, WallpaperLibraryEntry, WallpaperSource, is_single_wallpaper_project_dir,
    is_supported_media_wallpaper_file, resolve_preview_path, scan_wallpaper_library,
};

pub use material::{
    EffectDefinition, EffectFboSpec, EffectPassBind, EffectPassSpec, MaterialDefinition,
    MaterialPass, ModelDefinition,
};
pub use music::{
    MUSIC_MANIFEST_FILE, ensure_music_wallpaper_dir, is_music_wallpaper_dir, music_wallpaper_dir,
};
pub use particle::{
    ParticleChild, ParticleControlPoint, ParticleDefinition, ParticleEntry,
    ParticleInstanceOverride,
};
pub use project::{
    ComboOption, ProjectError, ProjectGeneral, ProjectProperty, Result, WallpaperProject,
    WallpaperType,
};
pub use scene::{
    BoundPropertyValue, CameraPathKeyframe, CameraPathTrack, CameraPathsFile, DynamicValue,
    EffectPassOverride, OrthogonalProjection, SceneCamera, SceneDocument, SceneEffect,
    SceneGeneral, SceneObject, SceneObjectKind, UserPropertyBinding, parse_vec2_str,
    parse_vec3_str,
};
pub use steam::{
    WALLPAPER_ENGINE_APP_ID, WallpaperEnginePaths, auto_detect_wallpaper_engine_paths,
    parse_steam_library_paths, resolve_we_assets_dir,
};
pub use stream::{
    STREAM_MANIFEST_FILE, STREAM_MANIFEST_SCHEMA_VERSION, STREAM_TELEMETRY_PREFIX, StreamManifest,
    StreamTelemetry, is_stream_wallpaper_dir, validate_stream_media_url,
    youtube_stream_format_selector, youtube_stream_format_selector_with_protocol,
};
pub use youtube::{
    ValidatedYouTubeUrl, YouTubeQuality, build_youtube_folder_slug, find_external_ffmpeg,
    find_external_ytdlp, is_valid_video_id, parse_and_validate_youtube_url,
};

/// Returns the crate identifier for smoke testing the workspace layout.
#[must_use]
pub const fn crate_name() -> &'static str {
    "frame-scene"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholder_smoke_test() {
        assert_eq!(crate_name(), "frame-scene");
    }
}
