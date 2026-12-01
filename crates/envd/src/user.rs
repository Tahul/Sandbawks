//! Run-as-user support (issue #63).
//!
//! The E2B SDK says which user a command or file operation runs as by sending
//! it as the username of an HTTP Basic `Authorization` header (and, on
//! `/files`, as a `username` query parameter). Upstream envd resolves that name
//! and runs the work as that user. This module is envd's half of that contract.
//!
//! The gateway carries the header to envd as the gRPC `authorization` metadata
//! entry; [`requested_user`] reads the username out of it. The vendored protos
//! have no user field and must stay byte-identical to upstream, so metadata is
//! the only channel.
//!
//! # The SDK's implicit user
//!
//! The SDK sends the username `user` on every request, whether or not the
//! caller chose a user: it is the SDK's own default, so envd cannot tell the
//! two apart. When a template sets a `defaultUser` other than `user`, work
//! would therefore never run as it. [`effective_request`] fixes that: with a
//! configured default other than `user`, a request naming `user` is treated as
//! naming nobody and gets the configured default. Any other name stays as
//! requested, so `root` or a third user still selects that account. With no
//! `defaultUser` set (default `user`) nothing changes.
//!
//! The one thing this takes away: on an image configured with a `defaultUser`
//! other than `user`, a request cannot select an account literally named
//! `user` (even one the image has). Run such work through the `defaultUser`
//! itself, or name `user` as a service user, which is resolved separately.
//!
//! # When envd is root
//!
//! A request's user (or, if it names none, the default user from
//! `SANDBAWKS_ENVD_DEFAULT_USER`, falling back to `user`) is looked up in the
//! image's `/etc/passwd` and `/etc/group` by plain file parsing (no NSS). Spawned
//! processes then `setgroups` (the user's supplementary groups), `setgid`,
//! `setuid` in `pre_exec` and get `HOME`, `USER`, `LOGNAME` set. Files envd
//! creates on the user's behalf are chowned to them.
//!
//! The default user missing from the image is not an error, whether the request
//! left it out or named it: an unmodified SDK always sends `user`, and an image
//! with no such account must keep working, so envd keeps running work as itself
//! (as the non-root branch already does). Any other user the request *named*
//! that does not exist is an error.
//!
//! # When envd is not root
//!
//! Behaviour is unchanged: everything runs as envd's own uid. A request naming
//! envd's own user, or naming the default user (what an unmodified SDK sends),
//! is accepted as a no-op. Any other user is refused, since envd cannot switch.

use std::io;
use std::path::Path;

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use nix::libc;
use nix::unistd::{fchownat, Gid, Uid};
use tonic::metadata::MetadataMap;
use tonic::Status;

/// Env var naming the user for requests that name none.
pub const DEFAULT_USER_ENV: &str = "SANDBAWKS_ENVD_DEFAULT_USER";

/// The E2B SDK's default user, used when [`DEFAULT_USER_ENV`] is unset or empty.
pub const FALLBACK_DEFAULT_USER: &str = "user";

const PASSWD_PATH: &str = "/etc/passwd";
const GROUP_PATH: &str = "/etc/group";

/// One `/etc/passwd` line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PasswdEntry {
    pub name: String,
    pub uid: u32,
    pub gid: u32,
    pub home: String,
}

/// One `/etc/group` line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupEntry {
    pub name: String,
    pub gid: u32,
    pub members: Vec<String>,
}

/// A user ready to be applied to a child process or file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedUser {
    pub name: String,
    pub uid: u32,
    pub gid: u32,
    pub home: String,
    /// Primary gid first, then every group listing the user as a member.
    pub groups: Vec<u32>,
}

/// Parse `/etc/passwd` text; malformed lines and comments are skipped.
pub fn parse_passwd(text: &str) -> Vec<PasswdEntry> {
    text.lines()
        .filter_map(|line| {
            let f: Vec<&str> = line.trim().split(':').collect();
            if f.len() < 6 || f[0].is_empty() || f[0].starts_with('#') {
                return None;
            }
            Some(PasswdEntry {
                name: f[0].to_owned(),
                uid: f[2].parse().ok()?,
                gid: f[3].parse().ok()?,
                home: f[5].to_owned(),
            })
        })
        .collect()
}

/// Parse `/etc/group` text; malformed lines and comments are skipped.
pub fn parse_group(text: &str) -> Vec<GroupEntry> {
    text.lines()
        .filter_map(|line| {
            let f: Vec<&str> = line.trim().split(':').collect();
            if f.len() < 4 || f[0].is_empty() || f[0].starts_with('#') {
                return None;
            }
            Some(GroupEntry {
                name: f[0].to_owned(),
                gid: f[2].parse().ok()?,
                members: f[3]
                    .split(',')
                    .filter(|m| !m.is_empty())
                    .map(str::to_owned)
                    .collect(),
            })
        })
        .collect()
}

/// Resolve `entry` against the group table.
pub fn resolve_entry(entry: &PasswdEntry, groups: &[GroupEntry]) -> ResolvedUser {
    let mut gids = vec![entry.gid];
    for g in groups {
        if g.members.iter().any(|m| m == &entry.name) && !gids.contains(&g.gid) {
            gids.push(g.gid);
        }
    }
    ResolvedUser {
        name: entry.name.clone(),
        uid: entry.uid,
        gid: entry.gid,
        home: entry.home.clone(),
        groups: gids,
    }
}

/// Why a request's user could not be honoured.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UserError {
    /// The request named a user the image does not have.
    Unknown(String),
    /// envd is not root and was asked for a user other than its own.
    CannotSwitch { requested: String, euid: u32 },
}

impl From<UserError> for Status {
    fn from(e: UserError) -> Self {
        match e {
            UserError::Unknown(u) => Status::invalid_argument(format!("invalid username: '{u}'")),
            UserError::CannotSwitch { requested, euid } => Status::permission_denied(format!(
                "cannot run as user '{requested}': envd is not root (uid {euid}) and can only run as its own user"
            )),
        }
    }
}

/// Decide who a request runs as. `None` means envd's own identity.
///
/// * `euid` - envd's effective uid.
/// * `requested` - the username the request named, if any.
/// * `default_user` - the configured default (see [`default_user`]).
pub fn decide(
    euid: u32,
    requested: Option<&str>,
    default_user: &str,
    passwd: &[PasswdEntry],
    groups: &[GroupEntry],
) -> Result<Option<ResolvedUser>, UserError> {
    if euid == 0 {
        let name = requested.unwrap_or(default_user);
        return match passwd.iter().find(|p| p.name == name) {
            Some(p) => Ok(Some(resolve_entry(p, groups))),
            // The default user, named or not, may be missing from the image:
            // an unmodified SDK always sends `user`, so naming it is not a
            // request for an account. Run as envd itself.
            None if name == default_user => Ok(None),
            None => Err(UserError::Unknown(name.to_owned())),
        };
    }
    let Some(name) = requested else {
        return Ok(None);
    };
    let is_self = passwd.iter().any(|p| p.name == name && p.uid == euid);
    if is_self || name == default_user {
        Ok(None)
    } else {
        Err(UserError::CannotSwitch {
            requested: name.to_owned(),
            euid,
        })
    }
}

/// The username a request effectively asks for, given the configured default.
///
/// The SDK sends `user` on every request (its own default), so when the
/// configured default is something else a request naming `user` is "no
/// preference" and becomes `None`, which [`decide`] resolves to the configured
/// default. Every other name, and every request when the default is `user`
/// itself, passes through unchanged. See the module docs for the edge case.
pub fn effective_request<'a>(requested: Option<&'a str>, default_user: &str) -> Option<&'a str> {
    match requested {
        Some(FALLBACK_DEFAULT_USER) if default_user != FALLBACK_DEFAULT_USER => None,
        other => other,
    }
}

/// The configured default user: [`DEFAULT_USER_ENV`], else `user`.
pub fn default_user() -> String {
    default_user_from(std::env::var(DEFAULT_USER_ENV).ok().as_deref())
}

/// [`default_user`] with the env value passed in.
fn default_user_from(value: Option<&str>) -> String {
    value
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .unwrap_or(FALLBACK_DEFAULT_USER)
        .to_owned()
}

/// Username from a Basic `Authorization` value, if it carries a non-empty one.
/// Anything else (no header, another scheme, bad base64) means "no user", like
/// upstream, which ignores a request without Basic credentials.
pub fn basic_auth_username(value: &str) -> Option<String> {
    let (scheme, rest) = value.trim().split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("basic") {
        return None;
    }
    let decoded = STANDARD.decode(rest.trim()).ok()?;
    let creds = String::from_utf8(decoded).ok()?;
    let name = creds.split(':').next()?;
    (!name.is_empty()).then(|| name.to_owned())
}

/// The username a gRPC request names, from its `authorization` metadata.
pub fn requested_user(md: &MetadataMap) -> Option<String> {
    md.get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(basic_auth_username)
}

/// Resolve the user for a request against the real system: envd's euid, the
/// image's passwd and group files, and the configured default.
///
/// # Errors
///
/// A [`Status`] when the request names an unknown user, or a user other than
/// envd's own while envd is not root.
#[allow(clippy::result_large_err)]
pub fn resolve_for_request(md: &MetadataMap) -> Result<Option<ResolvedUser>, Status> {
    let requested = requested_user(md);
    let euid = Uid::effective().as_raw();
    let default = default_user();
    // Root needs the files to find anyone; a non-root envd needs them only to
    // recognise its own name. A missing file reads as empty.
    let read = |p: &str| std::fs::read_to_string(p).unwrap_or_default();
    let (passwd, groups) = if euid == 0 || requested.is_some() {
        (
            parse_passwd(&read(PASSWD_PATH)),
            parse_group(&read(GROUP_PATH)),
        )
    } else {
        (Vec::new(), Vec::new())
    };
    let requested = effective_request(requested.as_deref(), &default);
    decide(euid, requested, &default, &passwd, &groups).map_err(Status::from)
}

/// Resolve the user a template service runs as (issue #64) against the real
/// system. Unlike a request, a service that names a user the image lacks is an
/// error even when it is the default user. `None` means envd's own identity.
///
/// # Errors
///
/// [`UserError::Unknown`] when envd is root and the image has no such user;
/// [`UserError::CannotSwitch`] when envd is not root and the user is not its own.
pub fn resolve_named_user(name: &str) -> Result<Option<ResolvedUser>, UserError> {
    let read = |p: &str| std::fs::read_to_string(p).unwrap_or_default();
    // An empty default user never equals a (non-empty) service user, so the
    // default-user leniency in `decide` cannot apply.
    decide(
        Uid::effective().as_raw(),
        Some(name),
        "",
        &parse_passwd(&read(PASSWD_PATH)),
        &parse_group(&read(GROUP_PATH)),
    )
}

impl ResolvedUser {
    /// Make `cmd` run as this user: `HOME`, `USER` and `LOGNAME` (set before the
    /// caller's own envs, so a request can still override them), the user's home
    /// as the default working directory, and a `pre_exec` hook that drops
    /// privileges.
    pub fn apply_to_command(&self, cmd: &mut tokio::process::Command) {
        cmd.env("HOME", &self.home)
            .env("USER", &self.name)
            .env("LOGNAME", &self.name);
        if Path::new(&self.home).is_dir() {
            cmd.current_dir(&self.home);
        }
        let groups: Vec<libc::gid_t> = self.groups.clone();
        let (gid, uid) = (self.gid, self.uid);
        // SAFETY: the closure only calls `setgroups`, `setgid` and `setuid`,
        // which are async-signal-safe, and touches memory allocated before the
        // fork (`groups`), so it is valid on a multi-threaded parent. Order
        // matters: groups and gid need the privilege `setuid` gives up.
        unsafe {
            cmd.pre_exec(move || {
                if libc::setgroups(groups.len() as _, groups.as_ptr()) != 0
                    || libc::setgid(gid) != 0
                    || libc::setuid(uid) != 0
                {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }

    /// chown an open file to this user and group.
    pub fn fchown(&self, fd: std::os::fd::RawFd) -> io::Result<()> {
        nix::unistd::fchown(
            fd,
            Some(Uid::from_raw(self.uid)),
            Some(Gid::from_raw(self.gid)),
        )
        .map_err(io::Error::from)
    }

    /// chown `path` itself (never a symlink's target) to this user and group.
    pub fn chown(&self, path: &Path) -> io::Result<()> {
        fchownat(
            None,
            path,
            Some(Uid::from_raw(self.uid)),
            Some(Gid::from_raw(self.gid)),
            nix::fcntl::AtFlags::AT_SYMLINK_NOFOLLOW,
        )
        .map_err(io::Error::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PASSWD: &str = "root:x:0:0:root:/root:/bin/bash\n\
        # comment\n\
        bad line\n\
        user:x:1000:1000::/home/user:/bin/bash\n\
        nobody:x:65534:65534:nobody:/nonexistent:/usr/sbin/nologin\n";
    const GROUP: &str = "root:x:0:\n\
        user:x:1000:\n\
        docker:x:998:user,other\n\
        wheel:x:10:other\n";

    fn tables() -> (Vec<PasswdEntry>, Vec<GroupEntry>) {
        (parse_passwd(PASSWD), parse_group(GROUP))
    }

    #[test]
    fn default_user_falls_back_to_user() {
        assert_eq!(default_user_from(None), "user");
        assert_eq!(default_user_from(Some("  ")), "user");
        assert_eq!(default_user_from(Some(" dev ")), "dev");
    }

    #[test]
    fn root_accepts_a_named_default_user_the_image_lacks() {
        // An unmodified SDK sends `user`; an image without that account runs
        // the work as envd itself, exactly as when no user is named.
        let (p, g) = (parse_passwd(PASSWD), parse_group(GROUP));
        assert!(!p.iter().any(|e| e.name == "ghost"));
        assert_eq!(decide(0, Some("ghost"), "ghost", &p, &g), Ok(None));
        assert_eq!(decide(0, None, "ghost", &p, &g), Ok(None));
    }

    #[test]
    fn root_still_refuses_a_named_non_default_user_the_image_lacks() {
        let (p, g) = (parse_passwd(PASSWD), parse_group(GROUP));
        assert_eq!(
            decide(0, Some("ghost"), "user", &p, &g),
            Err(UserError::Unknown("ghost".into()))
        );
    }

    /// An SDK-shaped request: Basic auth with username `user` and no password.
    fn sdk_metadata(username: &str) -> MetadataMap {
        let mut md = MetadataMap::new();
        let creds = STANDARD.encode(format!("{username}:"));
        md.insert(
            "authorization",
            format!("Basic {creds}").parse().expect("value"),
        );
        md
    }

    /// What `resolve_for_request` computes, with the tables passed in.
    fn resolve(
        md: &MetadataMap,
        euid: u32,
        default: &str,
        p: &[PasswdEntry],
        g: &[GroupEntry],
    ) -> Result<Option<ResolvedUser>, UserError> {
        let requested = requested_user(md);
        decide(
            euid,
            effective_request(requested.as_deref(), default),
            default,
            p,
            g,
        )
    }

    const DEV_PASSWD: &str = "root:x:0:0:root:/root:/bin/sh\n\
        dev:x:1001:1001:dev:/home/dev:/bin/sh\n\
        user:x:1000:1000:user:/home/user:/bin/sh\n";

    #[test]
    fn the_sdk_default_user_means_the_configured_default() {
        let (p, g) = (parse_passwd(DEV_PASSWD), parse_group(GROUP));
        let md = sdk_metadata("user");
        // Image has both accounts: work runs as `dev`, not `user`.
        let u = resolve(&md, 0, "dev", &p, &g).unwrap().unwrap();
        assert_eq!(u.name, "dev");
        // Image has only `dev`: the request does not fail with `invalid username`.
        let only_dev = parse_passwd("dev:x:1001:1001:dev:/home/dev:/bin/sh\n");
        let u = resolve(&md, 0, "dev", &only_dev, &g).unwrap().unwrap();
        assert_eq!(u.name, "dev");
    }

    #[test]
    fn an_explicit_other_user_still_wins_over_the_configured_default() {
        let (p, g) = (parse_passwd(DEV_PASSWD), parse_group(GROUP));
        let root = resolve(&sdk_metadata("root"), 0, "dev", &p, &g)
            .unwrap()
            .unwrap();
        assert_eq!(root.uid, 0);
        assert_eq!(
            resolve(&sdk_metadata("ghost"), 0, "dev", &p, &g),
            Err(UserError::Unknown("ghost".into()))
        );
        // And naming the configured default explicitly is the same account.
        let dev = resolve(&sdk_metadata("dev"), 0, "dev", &p, &g)
            .unwrap()
            .unwrap();
        assert_eq!(dev.name, "dev");
    }

    #[test]
    fn with_no_configured_default_nothing_changes() {
        let (p, g) = (parse_passwd(DEV_PASSWD), parse_group(GROUP));
        let u = resolve(&sdk_metadata("user"), 0, "user", &p, &g)
            .unwrap()
            .unwrap();
        assert_eq!(u.name, "user");
        assert_eq!(effective_request(Some("user"), "user"), Some("user"));
        assert_eq!(effective_request(None, "user"), None);
        assert_eq!(effective_request(Some("root"), "user"), Some("root"));
        // An unset variable falls back to `user`, so no remapping either.
        assert_eq!(
            effective_request(Some("user"), &default_user_from(None)),
            Some("user")
        );
    }

    #[test]
    fn the_account_named_user_cannot_be_asked_for_when_a_default_is_set() {
        // Documented edge case: `user` now means "the default".
        assert_eq!(effective_request(Some("user"), "dev"), None);
    }

    #[test]
    fn non_root_accepts_the_sdk_user_when_a_default_is_set() {
        let (p, g) = (parse_passwd(DEV_PASSWD), parse_group(GROUP));
        assert_eq!(
            resolve(&sdk_metadata("user"), 1001, "dev", &p, &g),
            Ok(None)
        );
    }

    #[test]
    fn parses_passwd_skipping_junk() {
        let p = parse_passwd(PASSWD);
        assert_eq!(p.len(), 3);
        assert_eq!(p[1].name, "user");
        assert_eq!((p[1].uid, p[1].gid), (1000, 1000));
        assert_eq!(p[1].home, "/home/user");
    }

    #[test]
    fn parses_group_members() {
        let g = parse_group(GROUP);
        assert_eq!(g.len(), 4);
        assert_eq!(g[2].members, vec!["user", "other"]);
        assert!(g[0].members.is_empty());
    }

    #[test]
    fn resolve_collects_supplementary_groups() {
        let (p, g) = tables();
        let u = resolve_entry(&p[1], &g);
        assert_eq!(u.groups, vec![1000, 998]);
    }

    #[test]
    fn root_honours_requested_user() {
        let (p, g) = tables();
        let u = decide(0, Some("user"), "nobody", &p, &g).unwrap().unwrap();
        assert_eq!(u.uid, 1000);
        let r = decide(0, Some("root"), "user", &p, &g).unwrap().unwrap();
        assert_eq!((r.uid, r.home.as_str()), (0, "/root"));
    }

    #[test]
    fn root_uses_default_when_none_requested() {
        let (p, g) = tables();
        let u = decide(0, None, "user", &p, &g).unwrap().unwrap();
        assert_eq!(u.name, "user");
    }

    #[test]
    fn root_missing_default_user_runs_as_self() {
        let (p, g) = tables();
        assert_eq!(decide(0, None, "ghost", &p, &g), Ok(None));
    }

    #[test]
    fn root_unknown_requested_user_is_an_error() {
        let (p, g) = tables();
        assert_eq!(
            decide(0, Some("ghost"), "user", &p, &g),
            Err(UserError::Unknown("ghost".into()))
        );
    }

    #[test]
    fn non_root_no_user_or_own_user_is_a_noop() {
        let (p, g) = tables();
        assert_eq!(decide(1000, None, "user", &p, &g), Ok(None));
        assert_eq!(decide(65534, Some("nobody"), "x", &p, &g), Ok(None));
    }

    #[test]
    fn non_root_accepts_the_default_user_name() {
        let (p, g) = tables();
        assert_eq!(decide(65534, Some("user"), "user", &p, &g), Ok(None));
    }

    #[test]
    fn non_root_other_user_is_refused() {
        let (p, g) = tables();
        let err = decide(1000, Some("root"), "user", &p, &g).unwrap_err();
        assert_eq!(
            err,
            UserError::CannotSwitch {
                requested: "root".into(),
                euid: 1000
            }
        );
        assert_eq!(Status::from(err).code(), tonic::Code::PermissionDenied);
    }

    #[test]
    fn basic_auth_username_parsing() {
        // "user:" and "root:pw"
        assert_eq!(basic_auth_username("Basic dXNlcjo="), Some("user".into()));
        assert_eq!(
            basic_auth_username("basic cm9vdDpwdw=="),
            Some("root".into())
        );
        assert_eq!(basic_auth_username("Basic Og=="), None); // ":"
        assert_eq!(basic_auth_username("Bearer abc"), None);
        assert_eq!(basic_auth_username("Basic !!!"), None);
        assert_eq!(basic_auth_username("Basic"), None);
    }

    #[test]
    fn requested_user_reads_authorization_metadata() {
        let mut md = MetadataMap::new();
        assert_eq!(requested_user(&md), None);
        md.insert("authorization", "Basic cm9vdDo=".parse().unwrap());
        assert_eq!(requested_user(&md), Some("root".into()));
    }

    fn is_root() -> bool {
        Uid::effective().is_root()
    }

    #[test]
    fn root_only_chown_and_spawn() {
        if !is_root() {
            eprintln!("skipped: needs root");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("f");
        std::fs::write(&f, b"x").unwrap();
        let u = ResolvedUser {
            name: "nobody".into(),
            uid: 65534,
            gid: 65534,
            home: "/".into(),
            groups: vec![65534],
        };
        u.chown(&f).unwrap();
        use std::os::unix::fs::MetadataExt;
        assert_eq!(std::fs::metadata(&f).unwrap().uid(), 65534);

        let mut cmd = tokio::process::Command::new("/usr/bin/id");
        cmd.arg("-u");
        u.apply_to_command(&mut cmd);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let out = rt.block_on(cmd.output()).unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "65534");
    }
}
