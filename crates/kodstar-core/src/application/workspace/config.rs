// Purpose: Read ordered configuration layers and reuse one validated configuration per engine.
// Pattern: Bounded Cache.
// Usage: Workspace selection, cache administration and watch reloads.
// Related: crates/kodstar-core/src/application/workspace/settings.rs, crates/kodstar-core/src/application/workspace/mod.rs.

use super::settings::{Settings, SettingsOverrides};
use crate::domain::diagnostics::{Error, ErrorKind, Result};
use std::{
    fs::File,
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
    sync::{Arc, Mutex},
};

const MAX_CONFIG_BYTES: u64 = 1024 * 1024;
const MAX_REUSED_BYTES: usize = 64 * 1024;

struct Entry {
    layers: [Option<blake3::Hash>; 3],
    overrides: SettingsOverrides,
    settings: Settings,
    auto_jobs: bool,
}

#[derive(Clone, Default)]
pub(crate) struct Loader(Arc<Mutex<Option<Entry>>>);

impl std::fmt::Debug for Loader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Loader").finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Layer {
    Shared,
    Local,
    Explicit,
}

fn read(path: &Path, layer: Layer) -> Result<Option<String>> {
    // Local settings are untrusted checkout data. Re-open each time so a
    // replaced file or a link cannot inherit an earlier validation.
    let mut options = File::options();
    options.read(true).custom_flags(
        nix::libc::O_NONBLOCK
            | if layer == Layer::Local {
                nix::libc::O_NOFOLLOW
            } else {
                0
            },
    );
    let file = match options.open(path) {
        Ok(file) => file,
        Err(e) if layer != Layer::Explicit && e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(None);
        }
        Err(e) => return Err(Error::io("open configuration", path, e)),
    };
    let meta = file
        .metadata()
        .map_err(|e| Error::io("inspect configuration", path, e))?;
    if !meta.is_file() {
        return Err(Error::argument("configuration must be a regular file"));
    }
    if layer == Layer::Local && meta.nlink() != 1 {
        return Err(Error::argument(
            "project configuration must be a private regular file",
        ));
    }
    let mut text = String::with_capacity(meta.len().min(MAX_CONFIG_BYTES) as usize + 1);
    file.take(MAX_CONFIG_BYTES + 1)
        .read_to_string(&mut text)
        .map_err(|e| Error::io("read configuration", path, e))?;
    if text.len() as u64 > MAX_CONFIG_BYTES {
        return Err(Error::argument(format!(
            "configuration exceeds {MAX_CONFIG_BYTES} bytes: {}",
            path.display()
        )));
    }
    Ok(Some(text))
}

impl Loader {
    pub(crate) fn load(
        &self,
        home: &Path,
        local: Option<&Path>,
        explicit: Option<&Path>,
        overrides: &SettingsOverrides,
    ) -> Result<(Settings, bool)> {
        let sources = [
            read(&home.join("config.toml"), Layer::Shared)?,
            local.map(|p| read(p, Layer::Local)).transpose()?.flatten(),
            explicit
                .map(|p| read(p, Layer::Explicit))
                .transpose()?
                .flatten(),
        ];
        if sources.iter().all(Option::is_none) {
            return apply(Settings::default(), overrides, overrides.jobs.is_none());
        }

        // Include layer boundaries and CLI overrides. Equal mtimes and sizes
        // do not guarantee equal content. Never retain source bytes or failures.
        let reuse = sources.iter().flatten().map(String::len).sum::<usize>() <= MAX_REUSED_BYTES;
        let keys = reuse.then(|| {
            sources
                .each_ref()
                .map(|v| v.as_ref().map(|s| blake3::hash(s.as_bytes())))
        });
        if let Some(keys) = keys
            && let Some(entry) = self.0.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
            && entry.layers == keys
            && entry.overrides == *overrides
        {
            return Ok((entry.settings.clone(), entry.auto_jobs));
        }

        let invalid_toml = |error| {
            Error::private_input(
                ErrorKind::Argument,
                "invalid TOML configuration; check syntax (input excerpt omitted)",
                error,
            )
        };
        let mut builder = config::Config::builder();
        for (layer, text) in [Layer::Shared, Layer::Local, Layer::Explicit]
            .into_iter()
            .zip(sources)
        {
            let Some(text) = text else { continue };
            let source = config::File::from_str(&text, config::FileFormat::Toml);
            if layer == Layer::Local {
                let values = config::Config::builder()
                    .add_source(source)
                    .build()
                    .map_err(invalid_toml)?;
                for key in [
                    "cache_ttl_days",
                    "cache_budget_bytes",
                    "auto_gc_interval_seconds",
                ] {
                    if values.get::<config::Value>(key).is_ok() {
                        return Err(Error::argument(format!(
                            "{key} is a global setting; remove it from .kodstar/config.toml"
                        )));
                    }
                }
                builder = builder.add_source(values);
            } else {
                builder = builder.add_source(source);
            }
        }
        let config = builder.build().map_err(invalid_toml)?;
        let auto_jobs = overrides.jobs.is_none() && config.get::<usize>("jobs").is_err();
        let settings=config.try_deserialize().map_err(|error|Error::private_input(
            ErrorKind::Argument,"invalid configuration fields; check supported keys and value types (input excerpt omitted)",error))?;
        let (settings, auto_jobs) = apply(settings, overrides, auto_jobs)?;
        if let Some(layers) = keys
            && settings.exclude.len() + settings.language_overrides.len() <= 256
        {
            let entry = Entry {
                layers,
                overrides: overrides.clone(),
                settings: settings.clone(),
                auto_jobs,
            };
            *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(entry);
        }
        Ok((settings, auto_jobs))
    }
}

fn apply(
    mut settings: Settings,
    overrides: &SettingsOverrides,
    auto_jobs: bool,
) -> Result<(Settings, bool)> {
    if let Some(jobs) = overrides.jobs {
        settings.jobs = jobs;
    }
    if let Some(bytes) = overrides.memory_budget {
        settings.memory_budget = bytes;
    }
    if let Some(bytes) = overrides.max_file_bytes {
        settings.max_file_bytes = bytes;
    }
    settings.validate()?;
    Ok((settings, auto_jobs))
}
