//! Seed a freshly mounted volume from an image directory, the way `useradd -m`
//! seeds a home from `/etc/skel` (issue #56).
//!
//! The controller lists the volumes to seed in [`POPULATE_ENV`] as a JSON array
//! of [`PopulateEntry`]. At startup [`populate_volumes`] runs, for each entry:
//! marker check, then a no-clobber recursive copy, then the marker write. The
//! marker ([`MARKER`]) is written last, so a copy that failed part way is
//! retried on the next start (safe, because nothing is ever overwritten), and a
//! volume that was seeded once is never seeded again, so files the user deleted
//! do not come back.
//!
//! Rust note for Python readers: `io::Result<T>` is `Result<T, io::Error>`; the
//! `?` operator returns early with the error, like an uncaught exception, but
//! visible in the function signature.

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::unix::fs::{symlink, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use nix::fcntl::AtFlags;
use nix::sys::stat::{utimensat, UtimensatFlags};
use nix::sys::time::TimeSpec;
use nix::unistd::{fchownat, Gid, Uid};
use serde::Deserialize;

/// Env var carrying the JSON list of volumes to seed. Mirrors
/// `sandbawks_types::ENVD_POPULATE_ENV`; envd cannot depend on that kube-heavy
/// crate, so a dev-dependency test pins the two together.
pub const POPULATE_ENV: &str = "SANDBAWKS_ENVD_POPULATE";

/// File written at the volume root once seeding succeeded. Mirrors
/// `sandbawks_types::POPULATED_MARKER` (pinned by the same test).
pub const MARKER: &str = ".sandbawks-populated";

/// One volume to seed. Mirrors `sandbawks_types::VolumePopulate`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct PopulateEntry {
    /// Where the volume is mounted in this container.
    pub mount_path: PathBuf,
    /// Image directory to copy from.
    pub source: PathBuf,
    /// Owner for copied files; applied only when envd runs as root.
    #[serde(default)]
    pub uid: Option<u32>,
    /// Group for copied files; applied only when envd runs as root.
    #[serde(default)]
    pub gid: Option<u32>,
}

/// Why seeding a volume failed. Any of these fails envd startup.
#[derive(Debug, thiserror::Error)]
pub enum PopulateError {
    /// The env var is not a JSON array of entries.
    #[error("{POPULATE_ENV} is not a valid JSON list of volumes: {0}")]
    Parse(#[from] serde_json::Error),
    /// The source is missing or not a directory.
    #[error("populate source {} for mount {} is not a directory", .from.display(), .mount.display())]
    SourceNotDirectory {
        /// Configured source.
        from: PathBuf,
        /// Mount it was meant to seed.
        mount: PathBuf,
    },
    /// The mount path is not an existing directory.
    #[error("populate mount {} is not a directory", .0.display())]
    MountNotDirectory(PathBuf),
    /// The source and the mount overlap: the source is the mount or under it
    /// (the volume hides it), or it contains the mount (the copy would recurse
    /// into its own destination).
    #[error("populate source {} overlaps the mount {}: it is the mount, under it, or contains it", .from.display(), .mount.display())]
    SourceOverlapsMount {
        /// Configured source.
        from: PathBuf,
        /// The overlapping mount.
        mount: PathBuf,
    },
    /// An I/O error while copying; no marker was written.
    #[error("populating {} from {}: {} failed: {}", .mount.display(), .from.display(), .path.display(), .error)]
    Io {
        /// Configured source.
        from: PathBuf,
        /// Mount being seeded.
        mount: PathBuf,
        /// The path the failing operation touched.
        path: PathBuf,
        /// Underlying error.
        error: io::Error,
    },
}

/// What [`populate_volume`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The marker was already present; nothing was copied.
    AlreadyPopulated,
    /// The copy finished and the marker was written.
    Populated {
        /// Entries (files, directories, symlinks) newly created on the volume.
        created: u64,
    },
}

/// Parse the env var value. Unset or empty means nothing to seed.
///
/// # Errors
///
/// [`PopulateError::Parse`] when the value is not a JSON array of entries.
pub fn parse_entries(raw: Option<OsString>) -> Result<Vec<PopulateEntry>, PopulateError> {
    let Some(raw) = raw.filter(|v| !v.is_empty()) else {
        return Ok(Vec::new());
    };
    Ok(serde_json::from_slice(raw.as_encoded_bytes())?)
}

/// Seed every volume named in [`POPULATE_ENV`]. Blocking: run it off the async
/// executor threads or before the server starts.
///
/// # Errors
///
/// The first [`PopulateError`]; later volumes are not attempted.
pub fn populate_volumes() -> Result<(), PopulateError> {
    for entry in parse_entries(std::env::var_os(POPULATE_ENV))? {
        let span = tracing::info_span!(
            "populate_volume",
            source = %entry.source.display(),
            mount = %entry.mount_path.display()
        );
        let _guard = span.enter();
        match populate_volume(&entry)? {
            Outcome::AlreadyPopulated => tracing::info!("volume already populated; skipping"),
            Outcome::Populated { created } => {
                tracing::info!(created, "volume populated from image directory");
            }
        }
    }
    Ok(())
}

/// Seed one volume: marker check, no-clobber copy, marker write.
///
/// # Errors
///
/// A [`PopulateError`] when the paths are unusable or the copy fails; the
/// marker is then not written.
pub fn populate_volume(entry: &PopulateEntry) -> Result<Outcome, PopulateError> {
    populate_volume_as(entry, default_user_ids)
}

/// [`populate_volume`] with the default-user lookup injected, so tests can pick
/// the account without touching the process environment or `/etc/passwd`.
fn populate_volume_as(
    entry: &PopulateEntry,
    default_ids: impl FnOnce(&PopulateEntry) -> Option<(u32, u32)>,
) -> Result<Outcome, PopulateError> {
    let (source, mount) = (&entry.source, &entry.mount_path);
    let io_err = |path: &Path| {
        let path = path.to_path_buf();
        move |error| PopulateError::Io {
            from: source.clone(),
            mount: mount.clone(),
            path,
            error,
        }
    };

    let marker = mount.join(MARKER);
    if marker.symlink_metadata().is_ok() {
        return Ok(Outcome::AlreadyPopulated);
    }
    if !mount.is_dir() {
        return Err(PopulateError::MountNotDirectory(mount.clone()));
    }
    if !source.is_dir() {
        return Err(PopulateError::SourceNotDirectory {
            from: source.clone(),
            mount: mount.clone(),
        });
    }
    // Compare canonical paths so a symlinked source cannot dodge the check.
    let canon_source = fs::canonicalize(source).map_err(io_err(source))?;
    let canon_mount = fs::canonicalize(mount).map_err(io_err(mount))?;
    if canon_source.starts_with(&canon_mount) || canon_mount.starts_with(&canon_source) {
        return Err(PopulateError::SourceOverlapsMount {
            from: source.clone(),
            mount: mount.clone(),
        });
    }

    let owner = Owner::resolve(entry.uid, entry.gid, default_ids(entry));
    // The mount root too: a fresh volume root is root-owned, so without this the
    // owner of the seeded files could not create anything new in its home. Only
    // ownership changes; the mode stays whatever the volume has (kubelet's
    // fsGroup handling makes it setgid and group-writable), not the source's.
    chown_mount_root(mount, owner).map_err(io_err(mount))?;
    let created = copy_tree_no_clobber(source, mount, owner)?;
    write_marker(&marker, owner).map_err(io_err(&marker))?;
    Ok(Outcome::Populated { created })
}

/// Give the volume root to `owner`, keeping its permission bits (a chown can
/// clear setuid/setgid on some filesystems).
fn chown_mount_root(mount: &Path, owner: Option<Owner>) -> io::Result<()> {
    if owner.is_none() {
        return Ok(());
    }
    let mode = fs::metadata(mount)?.mode() & 0o7777;
    Owner::apply(owner, mount)?;
    fs::set_permissions(mount, fs::Permissions::from_mode(mode))
}

/// The uid and primary gid of the template's `defaultUser`, looked up in the
/// image's account database the way envd resolves users for requests. `None`
/// when envd is not root, the entry already names a non-root owner (an explicit
/// non-root `runAsUser` wins), no default user is configured, or the image has
/// no such account (a warning is logged and seeding proceeds as before).
fn default_user_ids(entry: &PopulateEntry) -> Option<(u32, u32)> {
    let configured = std::env::var(crate::user::DEFAULT_USER_ENV).ok();
    // Read the account database only when it can matter.
    let passwd = if Uid::effective().is_root() {
        std::fs::read_to_string("/etc/passwd").unwrap_or_default()
    } else {
        String::new()
    };
    default_user_ids_from(
        Uid::effective().is_root(),
        entry.uid,
        configured.as_deref(),
        &passwd,
    )
}

/// [`default_user_ids`] with the process state passed in: whether envd is
/// root, the pod's `runAsUser`, the configured default user and the text of the
/// image's `/etc/passwd`.
fn default_user_ids_from(
    is_root: bool,
    run_as_user: Option<u32>,
    configured: Option<&str>,
    passwd: &str,
) -> Option<(u32, u32)> {
    if !is_root || explicit_non_root(run_as_user) {
        return None;
    }
    let name = configured_default_user(configured)?;
    let ids = lookup_ids(&name, &crate::user::parse_passwd(passwd));
    if ids.is_none() {
        tracing::warn!(
            user = %name,
            "default user not found in the image's /etc/passwd; seeding without its ownership"
        );
    }
    ids
}

/// True when the pod names a non-root `runAsUser`.
fn explicit_non_root(uid: Option<u32>) -> bool {
    uid.is_some_and(|u| u != 0)
}

/// The default user the template set, trimmed; `None` when unset or blank.
/// Unlike requests, populate does not fall back to the SDK's `user`: no
/// `defaultUser` means the template asked for no such ownership.
fn configured_default_user(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
}

/// `(uid, primary gid)` of `name` in `passwd`.
fn lookup_ids(name: &str, passwd: &[crate::user::PasswdEntry]) -> Option<(u32, u32)> {
    passwd
        .iter()
        .find(|p| p.name == name)
        .map(|p| (p.uid, p.gid))
}

/// Ownership to apply to copied entries; only honoured by root.
#[derive(Debug, Clone, Copy)]
struct Owner {
    uid: Option<Uid>,
    gid: Option<Gid>,
}

impl Owner {
    /// `None` unless envd runs as root and a uid or gid was requested. A
    /// non-root envd creates files as itself, which is what `runAsUser` plus
    /// `fsGroup` already gives the sandbox user.
    fn resolve(
        uid: Option<u32>,
        gid: Option<u32>,
        default_user: Option<(u32, u32)>,
    ) -> Option<Self> {
        if !Uid::effective().is_root() {
            return None;
        }
        // The default user's ids replace the pod's, which are root or absent
        // here (`default_user_ids` returns `None` for an explicit non-root uid).
        let (uid, gid) = match default_user {
            Some((u, g)) => (Some(u), Some(g)),
            None => (uid, gid),
        };
        if uid.is_none() && gid.is_none() {
            return None;
        }
        Some(Self {
            uid: uid.map(Uid::from_raw),
            gid: gid.map(Gid::from_raw),
        })
    }

    /// chown `path` itself (never a symlink's target).
    fn apply(owner: Option<Self>, path: &Path) -> io::Result<()> {
        let Some(owner) = owner else { return Ok(()) };
        fchownat(
            None,
            path,
            owner.uid,
            owner.gid,
            AtFlags::AT_SYMLINK_NOFOLLOW,
        )
        .map_err(io::Error::from)
    }
}

/// Copy `src` into `dst` recursively without overwriting anything already
/// there (like `cp -rn`). Keeps modes, symlinks and mtimes. Sockets, FIFOs and
/// device nodes are skipped with a warning. Returns how many entries were
/// newly created.
///
/// A failure is reported as [`PopulateError::Io`] naming the path involved.
fn copy_tree_no_clobber(
    src: &Path,
    dst: &Path,
    owner: Option<Owner>,
) -> Result<u64, PopulateError> {
    copy_dir(src, dst, owner).map_err(|(path, error)| PopulateError::Io {
        from: src.to_path_buf(),
        mount: dst.to_path_buf(),
        path,
        error,
    })
}

type CopyResult<T> = Result<T, (PathBuf, io::Error)>;

/// Tag an `io::Error` with the path it concerns.
fn at<T>(path: &Path, result: io::Result<T>) -> CopyResult<T> {
    result.map_err(|e| (path.to_path_buf(), e))
}

fn copy_dir(src: &Path, dst: &Path, owner: Option<Owner>) -> CopyResult<u64> {
    let mut created = 0;
    for item in at(src, fs::read_dir(src))? {
        let item = at(src, item)?;
        let from = item.path();
        let to = dst.join(item.file_name());
        let meta = at(&from, fs::symlink_metadata(&from))?;
        let kind = meta.file_type();
        let existing = to.symlink_metadata().ok();

        if kind.is_dir() {
            match existing {
                Some(e) if e.is_dir() => created += copy_dir(&from, &to, owner)?,
                // A file or symlink already sits where the directory would go.
                Some(_) => {}
                None => {
                    at(&to, fs::create_dir(&to))?;
                    // Owner and (owner-writable) mode up front: if the copy fails
                    // below, the retry sees an existing directory and will not
                    // revisit it, so it must already be close to final.
                    at(&to, Owner::apply(owner, &to))?;
                    at(
                        &to,
                        fs::set_permissions(
                            &to,
                            fs::Permissions::from_mode((meta.mode() & 0o7777) | 0o700),
                        ),
                    )?;
                    created += 1 + copy_dir(&from, &to, owner)?;
                    // Exact mode and mtime last: a read-only directory must
                    // still be fillable, and filling it bumps its mtime.
                    finish(&to, &meta, owner)?;
                }
            }
        } else if existing.is_some() {
            // No-clobber: leave whatever is there.
        } else if kind.is_symlink() {
            let target = at(&from, fs::read_link(&from))?;
            at(&to, symlink(&target, &to))?;
            at(&to, Owner::apply(owner, &to))?;
            at(&to, set_mtime(&to, &meta))?;
            created += 1;
        } else if kind.is_file() {
            copy_file(&from, &to, &meta, owner)?;
            created += 1;
        } else {
            tracing::warn!(path = %from.display(), "skipping special file while populating");
        }
    }
    Ok(created)
}

/// Copy one regular file atomically: write a temporary sibling, give it its
/// final mode, owner and mtime, then rename it into place. An interrupted write
/// therefore never leaves a truncated file under the real name, which the
/// no-clobber retry would accept as complete.
fn copy_file(from: &Path, to: &Path, meta: &fs::Metadata, owner: Option<Owner>) -> CopyResult<()> {
    copy_file_with(from, to, meta, owner, |reader, writer| {
        io::copy(reader, writer).map(|_| ())
    })
}

/// [`copy_file`] with the byte transfer injected, so tests can fail it midway.
fn copy_file_with(
    from: &Path,
    to: &Path,
    meta: &fs::Metadata,
    owner: Option<Owner>,
    transfer: impl FnOnce(&mut File, &mut File) -> io::Result<()>,
) -> CopyResult<()> {
    let tmp = sibling_tmp(to);
    let result = write_then_publish(from, &tmp, to, meta, owner, transfer);
    if result.is_err() {
        // Best effort: a leftover is removed and recreated by the retry anyway.
        let _ = fs::remove_file(&tmp);
    }
    result
}

fn write_then_publish(
    from: &Path,
    tmp: &Path,
    to: &Path,
    meta: &fs::Metadata,
    owner: Option<Owner>,
    transfer: impl FnOnce(&mut File, &mut File) -> io::Result<()>,
) -> CopyResult<()> {
    let mut reader = at(from, File::open(from))?;
    // A temp file left by a crashed earlier run is ours; discard it.
    match fs::remove_file(tmp) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return at(tmp, Err(e)),
        _ => {}
    }
    let mut writer = at(
        tmp,
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(tmp),
    )?;
    at(tmp, transfer(&mut reader, &mut writer))?;
    drop(writer);
    finish(tmp, meta, owner)?;
    // Another writer cannot exist yet (envd has not started serving), but never
    // replace an entry that appeared since the existence check in `copy_dir`.
    if to.symlink_metadata().is_ok() {
        return at(tmp, fs::remove_file(tmp));
    }
    at(to, fs::rename(tmp, to))
}

/// Temporary name next to `path`, in the same directory so `rename` stays on
/// one filesystem.
fn sibling_tmp(path: &Path) -> PathBuf {
    let mut name = OsString::from(".sandbawks-tmp-");
    name.push(path.file_name().unwrap_or_default());
    path.with_file_name(name)
}

/// Apply the source's permission bits, the requested owner and its mtime.
/// Mode goes after chown so a setuid bit survives.
fn finish(to: &Path, meta: &fs::Metadata, owner: Option<Owner>) -> CopyResult<()> {
    at(to, Owner::apply(owner, to))?;
    at(
        to,
        fs::set_permissions(to, fs::Permissions::from_mode(meta.mode() & 0o7777)),
    )?;
    at(to, set_mtime(to, meta))
}

/// Set `path`'s mtime (and atime) to the source's mtime without following links.
fn set_mtime(path: &Path, meta: &fs::Metadata) -> io::Result<()> {
    let mtime = TimeSpec::new(meta.mtime(), meta.mtime_nsec());
    utimensat(None, path, &mtime, &mtime, UtimensatFlags::NoFollowSymlink).map_err(io::Error::from)
}

/// Publish the marker atomically: prepare a temporary file (create, chown),
/// and rename it into place only once every fallible step succeeded, so an
/// error never leaves a marker behind.
fn write_marker(marker: &Path, owner: Option<Owner>) -> io::Result<()> {
    write_marker_with(marker, |tmp| Owner::apply(owner, tmp))
}

/// [`write_marker`] with the preparation of the temporary file injected.
fn write_marker_with(
    marker: &Path,
    prepare: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<()> {
    let tmp = sibling_tmp(marker);
    let result = fs::write(&tmp, b"")
        .and_then(|()| prepare(&tmp))
        .and_then(|()| fs::rename(&tmp, marker));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn entry(source: &Path, mount: &Path) -> PopulateEntry {
        PopulateEntry {
            mount_path: mount.to_path_buf(),
            source: source.to_path_buf(),
            uid: None,
            gid: None,
        }
    }

    /// A skel-like source: executable file, nested dir, symlink, old mtime.
    fn make_skel(root: &Path) -> PathBuf {
        let skel = root.join("skel");
        fs::create_dir_all(skel.join("config/app")).expect("mkdir");
        fs::write(skel.join(".bashrc"), "export A=1\n").expect("write");
        fs::write(skel.join("config/app/run.sh"), "#!/bin/sh\n").expect("write");
        fs::set_permissions(
            skel.join("config/app/run.sh"),
            fs::Permissions::from_mode(0o750),
        )
        .expect("chmod");
        symlink(".bashrc", skel.join(".profile")).expect("symlink");
        let old = TimeSpec::new(1_000_000_000, 0);
        utimensat(
            None,
            &skel.join(".bashrc"),
            &old,
            &old,
            UtimensatFlags::NoFollowSymlink,
        )
        .expect("utimens");
        skel
    }

    #[test]
    fn copy_reproduces_tree_modes_symlinks_and_mtimes() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let skel = make_skel(tmp.path());
        let vol = tmp.path().join("vol");
        fs::create_dir(&vol).expect("mkdir vol");

        let outcome = populate_volume(&entry(&skel, &vol)).expect("populate");

        // .bashrc, .profile, config, config/app, run.sh
        assert_eq!(outcome, Outcome::Populated { created: 5 });
        assert_eq!(
            fs::read_to_string(vol.join(".bashrc")).expect("read"),
            "export A=1\n"
        );
        let run = vol.join("config/app/run.sh");
        assert_eq!(fs::metadata(&run).expect("meta").mode() & 0o7777, 0o750);
        assert_eq!(
            fs::read_link(vol.join(".profile")).expect("readlink"),
            PathBuf::from(".bashrc")
        );
        assert_eq!(
            fs::metadata(vol.join(".bashrc")).expect("meta").mtime(),
            1_000_000_000
        );
        assert!(vol.join(MARKER).exists(), "marker written");
    }

    #[test]
    fn default_user_helpers_resolve_without_root() {
        use crate::user::parse_passwd;
        assert!(explicit_non_root(Some(1000)));
        assert!(!explicit_non_root(Some(0)), "runAsUser 0 is not non-root");
        assert!(!explicit_non_root(None));
        assert_eq!(configured_default_user(None), None);
        assert_eq!(configured_default_user(Some("  ")), None);
        assert_eq!(
            configured_default_user(Some(" dev ")).as_deref(),
            Some("dev")
        );
        let passwd =
            parse_passwd("root:x:0:0::/root:/bin/sh\ndev:x:1234:2345:d:/home/dev:/bin/sh\n");
        assert_eq!(lookup_ids("dev", &passwd), Some((1234, 2345)));
        assert_eq!(lookup_ids("ghost", &passwd), None);
    }

    const PASSWD: &str = "root:x:0:0::/root:/bin/sh\ndev:x:1234:2345:d:/home/dev:/bin/sh\n";

    #[test]
    fn default_user_ids_follow_the_precedence_rules() {
        // Root, no runAsUser (or 0), default user present: its ids.
        assert_eq!(
            default_user_ids_from(true, None, Some("dev"), PASSWD),
            Some((1234, 2345))
        );
        assert_eq!(
            default_user_ids_from(true, Some(0), Some(" dev "), PASSWD),
            Some((1234, 2345))
        );
        // An explicit non-root runAsUser wins even though the user exists.
        assert_eq!(
            default_user_ids_from(true, Some(1000), Some("dev"), PASSWD),
            None
        );
        // A non-root envd is unchanged.
        assert_eq!(
            default_user_ids_from(false, None, Some("dev"), PASSWD),
            None
        );
        // No defaultUser configured: no change.
        assert_eq!(default_user_ids_from(true, None, None, PASSWD), None);
        // Missing from the image: None (the warning path), not an error.
        assert_eq!(
            default_user_ids_from(true, None, Some("ghost"), PASSWD),
            None
        );
        assert_eq!(default_user_ids_from(true, None, Some("dev"), ""), None);
    }

    #[test]
    fn root_explicit_run_as_user_beats_present_default_user_when_seeding() {
        if !Uid::effective().is_root() {
            return; // chown to another account needs root
        }
        let tmp = tempfile::tempdir().expect("tempdir");
        let skel = make_skel(tmp.path());
        let vol = tmp.path().join("vol");
        fs::create_dir(&vol).expect("mkdir vol");
        let mut e = entry(&skel, &vol);
        e.uid = Some(1000);
        e.gid = Some(2000);

        populate_volume_as(&e, |e| {
            default_user_ids_from(true, e.uid, Some("dev"), PASSWD)
        })
        .expect("populate");

        for (path, uid, gid) in seeded_ids(&vol) {
            assert_eq!((uid, gid), (1000, 2000), "{}", path.display());
        }
        let root = fs::metadata(&vol).expect("root meta");
        assert_eq!((root.uid(), root.gid()), (1000, 2000), "mount root");
    }

    #[test]
    fn missing_default_user_still_seeds_and_writes_the_marker() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let skel = make_skel(tmp.path());
        let vol = tmp.path().join("vol");
        fs::create_dir(&vol).expect("mkdir vol");

        // Pretend to be root with a default user the image lacks.
        let outcome = populate_volume_as(&entry(&skel, &vol), |e| {
            default_user_ids_from(true, e.uid, Some("ghost"), PASSWD)
        })
        .expect("populate");

        assert!(matches!(outcome, Outcome::Populated { .. }));
        assert!(vol.join(MARKER).exists());
    }

    /// chown needs root; skip cleanly otherwise (as the failure tests do).
    fn seeded_ids(vol: &Path) -> Vec<(PathBuf, u32, u32)> {
        let mut out = Vec::new();
        for rel in [
            ".bashrc",
            ".profile",
            "config",
            "config/app",
            "config/app/run.sh",
            MARKER,
        ] {
            let p = vol.join(rel);
            let m = fs::symlink_metadata(&p).expect("meta");
            out.push((p, m.uid(), m.gid()));
        }
        out
    }

    #[test]
    fn root_seeds_tree_symlinks_and_marker_as_the_default_user() {
        if !Uid::effective().is_root() {
            return; // chown to another account needs root
        }
        let tmp = tempfile::tempdir().expect("tempdir");
        let skel = make_skel(tmp.path());
        let vol = tmp.path().join("vol");
        fs::create_dir(&vol).expect("mkdir vol");
        // Pod gives root / fsGroup only; the default user (4242:4343) must win.
        // A kubelet-style root: setgid and group-writable.
        fs::set_permissions(&vol, fs::Permissions::from_mode(0o2775)).expect("chmod vol");
        let mut e = entry(&skel, &vol);
        e.uid = Some(0);
        e.gid = Some(7);

        populate_volume_as(&e, |_| Some((4242, 4343))).expect("populate");

        for (path, uid, gid) in seeded_ids(&vol) {
            assert_eq!((uid, gid), (4242, 4343), "{}", path.display());
        }
        let root = fs::metadata(&vol).expect("root meta");
        assert_eq!((root.uid(), root.gid()), (4242, 4343), "mount root");
        assert_eq!(
            root.mode() & 0o7777,
            0o2775,
            "mount root mode kept, not the source's"
        );
        assert!(
            root.mode() & 0o200 != 0,
            "owner can create children in its home"
        );
        // The symlink itself was chowned, and its target left alone.
        assert_eq!(
            fs::read_link(vol.join(".profile")).expect("link"),
            PathBuf::from(".bashrc")
        );
    }

    #[test]
    fn root_without_default_user_ids_keeps_the_pod_ownership() {
        if !Uid::effective().is_root() {
            return;
        }
        let tmp = tempfile::tempdir().expect("tempdir");
        let skel = make_skel(tmp.path());
        let vol = tmp.path().join("vol");
        fs::create_dir(&vol).expect("mkdir vol");
        let mut e = entry(&skel, &vol);
        e.uid = Some(1000);
        e.gid = Some(2000);

        populate_volume_as(&e, |_| None).expect("populate");

        for (path, uid, gid) in seeded_ids(&vol) {
            assert_eq!((uid, gid), (1000, 2000), "{}", path.display());
        }
        let root = fs::metadata(&vol).expect("root meta");
        assert_eq!((root.uid(), root.gid()), (1000, 2000), "mount root");
    }

    #[test]
    fn copy_does_not_clobber_existing_files() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let skel = make_skel(tmp.path());
        let vol = tmp.path().join("vol");
        fs::create_dir(&vol).expect("mkdir vol");
        fs::write(vol.join(".bashrc"), "mine").expect("write");

        populate_volume(&entry(&skel, &vol)).expect("populate");

        assert_eq!(
            fs::read_to_string(vol.join(".bashrc")).expect("read"),
            "mine"
        );
        assert!(
            vol.join(".profile").exists(),
            "missing entries still copied"
        );
    }

    #[test]
    fn second_run_is_a_noop_and_does_not_resurrect_deleted_files() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let skel = make_skel(tmp.path());
        let vol = tmp.path().join("vol");
        fs::create_dir(&vol).expect("mkdir vol");
        populate_volume(&entry(&skel, &vol)).expect("first run");
        fs::remove_file(vol.join(".bashrc")).expect("user deletes file");

        let outcome = populate_volume(&entry(&skel, &vol)).expect("second run");

        assert_eq!(outcome, Outcome::AlreadyPopulated);
        assert!(!vol.join(".bashrc").exists(), "deleted file stays deleted");
    }

    #[test]
    fn failed_copy_writes_no_marker_and_retry_completes() {
        if Uid::effective().is_root() {
            return; // root ignores directory permissions, so the failure cannot be provoked
        }
        let tmp = tempfile::tempdir().expect("tempdir");
        let skel = make_skel(tmp.path());
        let vol = tmp.path().join("vol");
        fs::create_dir(&vol).expect("mkdir vol");
        // A read-only pre-existing directory makes creating run.sh inside fail.
        fs::create_dir_all(vol.join("config/app")).expect("mkdir");
        fs::set_permissions(vol.join("config/app"), fs::Permissions::from_mode(0o500))
            .expect("chmod");

        let err = populate_volume(&entry(&skel, &vol)).expect_err("copy must fail");

        assert!(matches!(err, PopulateError::Io { .. }), "{err}");
        assert!(!vol.join(MARKER).exists(), "no marker after a failure");

        fs::set_permissions(vol.join("config/app"), fs::Permissions::from_mode(0o755))
            .expect("chmod back");
        let outcome = populate_volume(&entry(&skel, &vol)).expect("retry");
        assert!(matches!(outcome, Outcome::Populated { .. }));
        assert!(vol.join(MARKER).exists());
    }

    #[test]
    fn retry_after_failure_inside_new_directory_keeps_its_mode() {
        if Uid::effective().is_root() {
            return; // root can read a mode-000 file, so the failure cannot be provoked
        }
        let tmp = tempfile::tempdir().expect("tempdir");
        let skel = make_skel(tmp.path());
        let app = skel.join("config/app");
        fs::set_permissions(&app, fs::Permissions::from_mode(0o750)).expect("chmod dir");
        fs::set_permissions(app.join("run.sh"), fs::Permissions::from_mode(0o000))
            .expect("chmod file");
        let vol = tmp.path().join("vol");
        fs::create_dir(&vol).expect("mkdir vol");

        populate_volume(&entry(&skel, &vol)).expect_err("unreadable source file fails the copy");
        assert!(!vol.join(MARKER).exists());

        fs::set_permissions(app.join("run.sh"), fs::Permissions::from_mode(0o750))
            .expect("chmod back");
        populate_volume(&entry(&skel, &vol)).expect("retry");
        let mode = fs::metadata(vol.join("config/app")).expect("meta").mode() & 0o7777;
        assert_eq!(
            mode, 0o750,
            "directory created by the failed run has the source mode"
        );
    }

    #[test]
    fn missing_or_non_directory_source_is_an_error() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let vol = tmp.path().join("vol");
        fs::create_dir(&vol).expect("mkdir vol");
        let file = tmp.path().join("file");
        fs::write(&file, "x").expect("write");

        for source in [tmp.path().join("absent"), file] {
            let err = populate_volume(&entry(&source, &vol)).expect_err("must fail");
            assert!(
                matches!(err, PopulateError::SourceNotDirectory { .. }),
                "{err}"
            );
            assert!(err.to_string().contains(&vol.display().to_string()));
        }
        assert!(!vol.join(MARKER).exists());
    }

    #[test]
    fn source_overlapping_mount_is_rejected_even_via_symlink() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let vol = tmp.path().join("vol");
        fs::create_dir_all(vol.join("skel")).expect("mkdir");
        let link = tmp.path().join("link");
        symlink(vol.join("skel"), &link).expect("symlink");

        for source in [vol.join("skel"), vol.clone(), link] {
            let err = populate_volume(&entry(&source, &vol)).expect_err("must fail");
            assert!(
                matches!(err, PopulateError::SourceOverlapsMount { .. }),
                "{err}"
            );
        }
    }

    /// A source that contains the mount would copy into its own destination.
    #[test]
    fn source_containing_the_mount_is_rejected_even_via_symlink() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let source = tmp.path().join("source");
        let vol = source.join("volume");
        fs::create_dir_all(&vol).expect("mkdir");
        fs::write(source.join("f"), "x").expect("write");
        let link = tmp.path().join("link");
        symlink(&source, &link).expect("symlink");

        for src in [source.clone(), link, tmp.path().to_path_buf()] {
            let err = populate_volume(&entry(&src, &vol)).expect_err("must fail");
            assert!(
                matches!(err, PopulateError::SourceOverlapsMount { .. }),
                "{err}"
            );
        }
        assert!(!vol.join(MARKER).exists());
        assert!(!vol.join("volume").exists(), "nothing was copied");
    }

    /// A write that dies midway must not leave a file under the real name.
    #[test]
    fn interrupted_file_write_leaves_no_partial_file_and_retry_is_complete() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let from = tmp.path().join("from");
        fs::write(&from, "complete contents").expect("write");
        fs::set_permissions(&from, fs::Permissions::from_mode(0o640)).expect("chmod");
        let meta = fs::symlink_metadata(&from).expect("meta");
        let to = tmp.path().join("to");

        let err = copy_file_with(&from, &to, &meta, None, |_, writer| {
            io::Write::write_all(writer, b"comp")?;
            Err(io::Error::other("injected fault"))
        })
        .expect_err("transfer fails");

        assert_eq!(err.1.to_string(), "injected fault");
        assert!(
            to.symlink_metadata().is_err(),
            "no partial file under the real name"
        );
        assert!(
            sibling_tmp(&to).symlink_metadata().is_err(),
            "temp file cleaned up"
        );

        copy_file(&from, &to, &meta, None).expect("retry");
        assert_eq!(fs::read_to_string(&to).expect("read"), "complete contents");
        assert_eq!(fs::metadata(&to).expect("meta").mode() & 0o7777, 0o640);
        assert_eq!(fs::metadata(&to).expect("meta").mtime(), meta.mtime());
    }

    /// A failure while preparing the marker must leave no marker, so the next
    /// start still populates.
    #[test]
    fn failed_marker_preparation_leaves_no_marker() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let marker = tmp.path().join(MARKER);

        write_marker_with(&marker, |_| Err(io::Error::other("chown refused")))
            .expect_err("preparation fails");

        assert!(marker.symlink_metadata().is_err(), "marker absent");
        assert!(
            sibling_tmp(&marker).symlink_metadata().is_err(),
            "temp cleaned up"
        );

        let skel = make_skel(tmp.path());
        let vol = tmp.path().join("vol");
        fs::create_dir(&vol).expect("mkdir vol");
        let outcome = populate_volume(&entry(&skel, &vol)).expect("populate");
        assert!(
            matches!(outcome, Outcome::Populated { .. }),
            "not AlreadyPopulated"
        );
    }

    #[test]
    fn missing_mount_is_an_error() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let skel = make_skel(tmp.path());
        let err = populate_volume(&entry(&skel, &tmp.path().join("nope"))).expect_err("fail");
        assert!(matches!(err, PopulateError::MountNotDirectory(_)));
    }

    #[test]
    fn parse_entries_handles_unset_empty_valid_and_malformed() {
        assert!(parse_entries(None).expect("unset").is_empty());
        assert!(parse_entries(Some(OsString::new()))
            .expect("empty")
            .is_empty());

        let parsed = parse_entries(Some(OsString::from(
            r#"[{"mount_path":"/home/user","source":"/etc/skel","uid":1000}]"#,
        )))
        .expect("valid");
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].uid, Some(1000));
        assert_eq!(parsed[0].gid, None);

        for bad in ["not json", "{}", r#"[{"source":"/x"}]"#] {
            let err = parse_entries(Some(OsString::from(bad))).expect_err("malformed");
            assert!(matches!(err, PopulateError::Parse(_)), "{bad}: {err}");
        }
    }

    /// envd mirrors the controller's constants and wire shape; keep them equal.
    #[test]
    fn mirrors_sandbawks_types_definitions() {
        assert_eq!(POPULATE_ENV, sandbawks_types::ENVD_POPULATE_ENV);
        assert_eq!(MARKER, sandbawks_types::POPULATED_MARKER);
        let wire = serde_json::to_string(&vec![sandbawks_types::VolumePopulate {
            mount_path: "/home/user".into(),
            source: "/etc/skel".into(),
            uid: Some(1000),
            gid: None,
        }])
        .expect("serialize");
        let parsed = parse_entries(Some(OsString::from(wire))).expect("parse");
        assert_eq!(parsed[0].mount_path, PathBuf::from("/home/user"));
        assert_eq!(parsed[0].uid, Some(1000));
    }
}
