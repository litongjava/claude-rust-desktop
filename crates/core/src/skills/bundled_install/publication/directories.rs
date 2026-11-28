//! Retained files keep their security metadata through hard links. Directories
//! are new inodes, so preserve their access controls when staging an upgrade.
use anyhow::Result;
use std::{fs, path::Path};

#[cfg(unix)]
pub(super) fn create(to: &Path, template: Option<&Path>) -> Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    let mut builder = fs::DirBuilder::new();
    if template.is_some() {
        builder.mode(0o700);
    }
    Ok(builder.create(to)?)
}

#[cfg(windows)]
pub(super) fn create(to: &Path, template: Option<&Path>) -> Result<()> {
    use windows::core::HSTRING;
    use windows::Win32::{
        Foundation::{LocalFree, HLOCAL},
        Security::{
            Authorization::{GetNamedSecurityInfoW, SE_FILE_OBJECT},
            DACL_SECURITY_INFORMATION, GROUP_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION,
            PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES,
        },
        Storage::FileSystem::CreateDirectoryExW,
    };
    let Some(template) = template else {
        return Ok(fs::create_dir(to)?);
    };
    let from = HSTRING::from(template);
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    unsafe {
        GetNamedSecurityInfoW(
            &from,
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            None,
            None,
            None,
            None,
            &mut descriptor,
        )
        .ok()?;
        let attributes = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            ..Default::default()
        };
        let result = CreateDirectoryExW(&from, &HSTRING::from(to), Some(&attributes));
        let _ = LocalFree(HLOCAL(descriptor.0));
        result?;
    }
    Ok(())
}

#[cfg(target_vendor = "apple")]
pub(super) fn finish(from: &Path, to: &Path, _: &fs::Metadata) -> Result<()> {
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

#[cfg(not(target_vendor = "apple"))]
pub(super) fn finish(_from: &Path, to: &Path, original: &fs::Metadata) -> Result<()> {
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
