use std::{
    ffi::CString,
    fs, io,
    mem::MaybeUninit,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::Path,
    ptr::{self, NonNull},
};

const ACL_TYPE_EXTENDED: libc::c_uint = 0x100;
const ACL_FIRST_ENTRY: libc::c_int = 0;
const ACL_NEXT_ENTRY: libc::c_int = -1;
const ACL_EXTENDED_DENY: libc::c_uint = 2;

unsafe extern "C" {
    fn acl_get_file(path: *const libc::c_char, kind: libc::c_uint) -> *mut libc::c_void;
    fn acl_get_entry(
        acl: *mut libc::c_void,
        selection: libc::c_int,
        entry: *mut *mut libc::c_void,
    ) -> libc::c_int;
    fn acl_get_tag_type(entry: *mut libc::c_void, tag: *mut libc::c_uint) -> libc::c_int;
    fn acl_free(acl: *mut libc::c_void) -> libc::c_int;
}

struct Acl(NonNull<libc::c_void>);

impl Drop for Acl {
    fn drop(&mut self) {
        unsafe { acl_free(self.0.as_ptr()) };
    }
}

pub(super) fn trusted_profile(profile: &Path) -> io::Result<bool> {
    let uid = unsafe { libc::geteuid() };
    let ancestors: Vec<_> = profile.ancestors().collect();
    for path in ancestors.into_iter().rev() {
        let metadata = fs::symlink_metadata(path)?;
        if !metadata.is_dir()
            || (metadata.uid() != uid && metadata.uid() != 0)
            || (metadata.mode() & 0o022 != 0 && metadata.mode() & 0o1000 == 0)
            || (path == profile && (metadata.uid() != uid || metadata.mode() & 0o7777 != 0o700))
            || !executable_local_volume(path)?
            || !no_acl_grants(path)?
        {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(super) fn executable_local_volume(path: &Path) -> io::Result<bool> {
    let path = CString::new(path.as_os_str().as_bytes())?;
    let mut filesystem = MaybeUninit::<libc::statfs>::uninit();
    if unsafe { libc::statfs(path.as_ptr(), filesystem.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let flags = unsafe { filesystem.assume_init() }.f_flags;
    let restricted = (libc::MNT_IGNORE_OWNERSHIP | libc::MNT_NOEXEC) as u32;
    Ok(flags & libc::MNT_LOCAL as u32 != 0 && flags & restricted == 0)
}

pub(super) fn no_acl_grants(path: &Path) -> io::Result<bool> {
    let path = CString::new(path.as_os_str().as_bytes())?;
    let acl = unsafe { acl_get_file(path.as_ptr(), ACL_TYPE_EXTENDED) };
    let Some(acl) = NonNull::new(acl).map(Acl) else {
        let error = io::Error::last_os_error();
        return match error.raw_os_error() {
            Some(libc::ENOENT) => Ok(true),
            _ => Err(error),
        };
    };
    let mut selection = ACL_FIRST_ENTRY;
    loop {
        let mut entry = ptr::null_mut();
        if unsafe { acl_get_entry(acl.0.as_ptr(), selection, &mut entry) } != 0 {
            let error = io::Error::last_os_error();
            return match error.raw_os_error() {
                Some(libc::EINVAL) => Ok(true),
                _ => Err(error),
            };
        }
        let mut tag = 0;
        if unsafe { acl_get_tag_type(entry, &mut tag) } != 0 {
            return Err(io::Error::last_os_error());
        }
        if tag != ACL_EXTENDED_DENY {
            return Ok(false);
        }
        selection = ACL_NEXT_ENTRY;
    }
}

#[cfg(test)]
mod tests {
    use std::{
        os::unix::fs::{DirBuilderExt, PermissionsExt},
        process::Command,
    };

    use super::*;

    #[test]
    fn writable_nonsticky_ancestor_cannot_anchor_cached_executables() {
        let shared = tempfile::tempdir().unwrap();
        let workspace = shared.path().canonicalize().unwrap();
        let profile = workspace.join("profile");
        fs::DirBuilder::new().mode(0o700).create(&profile).unwrap();
        assert!(trusted_profile(&profile).unwrap());
        fs::set_permissions(&workspace, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(!trusted_profile(&profile).unwrap());
    }

    #[test]
    fn deny_only_acl_is_private_but_an_allow_entry_is_not() {
        let parent = tempfile::tempdir().unwrap();
        let profile = parent.path().canonicalize().unwrap().join("profile");
        fs::DirBuilder::new().mode(0o700).create(&profile).unwrap();
        let chmod = |args: &[&str]| {
            assert!(
                Command::new("/bin/chmod")
                    .args(args)
                    .arg(&profile)
                    .status()
                    .unwrap()
                    .success()
            );
        };
        chmod(&["+a", "everyone deny delete"]);
        let deny_only = trusted_profile(&profile).unwrap();
        chmod(&["+a", "everyone allow add_file"]);
        let with_grant = trusted_profile(&profile).unwrap();
        chmod(&["-N"]);
        assert!(deny_only);
        assert!(!with_grant);
    }
}
