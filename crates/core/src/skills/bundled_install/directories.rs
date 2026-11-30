//! Copy access policy only between corresponding directories of the embedded tree.
use anyhow::Result;
use std::{fs, path::Path};
use walkdir::WalkDir;

pub(super) fn preserve(live: &Path, stage: &Path) -> Result<()> {
    for entry in WalkDir::new(stage).contents_first(true) {
        let entry = entry?;
        if !entry.file_type().is_dir() {
            continue;
        }
        // Never follow a component replaced by a link in the previous generation.
        let relative = entry.path().strip_prefix(stage)?;
        let mut from = live.to_owned();
        let mut corresponding = true;
        for part in relative.components() {
            from.push(part);
            match fs::symlink_metadata(&from) {
                Ok(meta) if ordinary_directory(&meta) => (),
                Ok(_) => {
                    corresponding = false;
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    corresponding = false;
                    break;
                }
                Err(e) => return Err(e.into()),
            }
        }
        if corresponding {
            let original = fs::symlink_metadata(&from)?;
            anyhow::ensure!(
                ordinary_directory(&original),
                "Bundled directory changed during refresh"
            );
            finish(&from, entry.path(), &original)?;
        }
    }
    Ok(())
}

fn ordinary_directory(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            return false;
        }
    }
    meta.is_dir()
}

#[cfg(target_vendor = "apple")]
fn finish(from: &Path, to: &Path, _: &fs::Metadata) -> Result<()> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let from = CString::new(from.as_os_str().as_bytes())?;
    let to = CString::new(to.as_os_str().as_bytes())?;
    if unsafe {
        libc::copyfile(
            from.as_ptr(),
            to.as_ptr(),
            std::ptr::null_mut(),
            libc::COPYFILE_METADATA,
        )
    } < 0
    {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}

#[cfg(all(unix, not(target_vendor = "apple")))]
fn finish(_from: &Path, to: &Path, original: &fs::Metadata) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{chown, MetadataExt};
        let current = fs::metadata(to)?;
        if (current.uid(), current.gid()) != (original.uid(), original.gid()) {
            chown(to, Some(original.uid()), Some(original.gid()))?;
        }
    }
    fs::set_permissions(to, original.permissions())?;
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        use rustix::{
            fs::{getxattr, removexattr, setxattr, XattrFlags},
            io::Errno,
        };
        // POSIX ACLs can grant different access even with identical mode bits.
        let mut bytes = vec![0; 65536];
        for acl in ["system.posix_acl_access", "system.posix_acl_default"] {
            match getxattr(_from, acl, bytes.as_mut_slice()) {
                Ok(size) => setxattr(to, acl, &bytes[..size], XattrFlags::empty())?,
                Err(Errno::NODATA) => match removexattr(to, acl) {
                    Ok(()) | Err(Errno::NODATA | Errno::NOTSUP) => {}
                    Err(error) => return Err(error.into()),
                },
                Err(Errno::NOTSUP) => {}
                Err(error) => return Err(error.into()),
            }
        }
    }
    Ok(())
}

#[cfg(windows)]
fn finish(from: &Path, to: &Path, original: &fs::Metadata) -> Result<()> {
    use windows::core::HSTRING;
    use windows::Win32::{
        Foundation::{LocalFree, HLOCAL},
        Security::{
            Authorization::{GetNamedSecurityInfoW, SE_FILE_OBJECT},
            EqualSid, GetSecurityDescriptorControl, SetFileSecurityW, DACL_SECURITY_INFORMATION,
            GROUP_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION,
            PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SE_DACL_PROTECTED,
            UNPROTECTED_DACL_SECURITY_INFORMATION,
        },
    };

    #[derive(Default)]
    struct Policy {
        descriptor: PSECURITY_DESCRIPTOR,
        owner: PSID,
        group: PSID,
    }
    impl Drop for Policy {
        fn drop(&mut self) {
            unsafe {
                let _ = LocalFree(HLOCAL(self.descriptor.0));
            }
        }
    }
    fn policy(path: &Path) -> Result<Policy> {
        let mut p = Policy::default();
        unsafe {
            GetNamedSecurityInfoW(
                &HSTRING::from(path),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                Some(&mut p.owner),
                Some(&mut p.group),
                None,
                None,
                &mut p.descriptor,
            )
            .ok()?;
        }
        Ok(p)
    }
    let source = policy(from)?;
    let target = policy(to)?;
    unsafe {
        let mut control = 0;
        let mut revision = 0;
        GetSecurityDescriptorControl(source.descriptor, &mut control, &mut revision)?;
        let mut fields = DACL_SECURITY_INFORMATION
            | if control & SE_DACL_PROTECTED.0 != 0 {
                PROTECTED_DACL_SECURITY_INFORMATION
            } else {
                UNPROTECTED_DACL_SECURITY_INFORMATION
            };
        if EqualSid(source.owner, target.owner).is_err() {
            fields |= OWNER_SECURITY_INFORMATION;
        }
        if EqualSid(source.group, target.group).is_err() {
            fields |= GROUP_SECURITY_INFORMATION;
        }
        fs::set_permissions(to, original.permissions())?;
        SetFileSecurityW(&HSTRING::from(to), fields, source.descriptor).ok()?;
    }
    Ok(())
}
