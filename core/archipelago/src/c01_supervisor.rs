//! Single-threaded, isolated CPython inside the native service MainPID.
//! No file, module name, Python path or source is accepted from argv/environment.
use anyhow::{ensure, Context, Result};
use std::ffi::CString;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

const MODULES: &[(&str, &str)] = &[
    ("c01_nts", include_str!("../../../scripts/c01_nts.py")),
    ("c01_recovery", include_str!("../../../scripts/c01_recovery.py")),
    ("c01_children", include_str!("../../../scripts/c01_children.py")),
    ("c01_views", include_str!("../../../scripts/c01_views.py")),
    ("c01_host_watch", include_str!("../../../scripts/c01_host_watch.py")),
    ("runtime_owner", include_str!("../../../scripts/runtime_owner.py")),
    ("c01_runtime_groups", include_str!("../../../scripts/c01_runtime_groups.py")),
    ("c01_runtime", include_str!("../../../scripts/c01_runtime.py")),
    ("c01_runtime_view", include_str!("../../../scripts/c01_runtime_view.py")),
    ("c01_access_client", include_str!("../../../scripts/c01_access_client.py")),
    ("c01_supervisor", include_str!("../../../scripts/c01_supervisor.py")),
];

fn protected(path: &Path) -> Result<()> {
    ensure!(path.is_absolute(), "C01 runtime path must be absolute");
    for part in path.ancestors() {
        let meta = std::fs::symlink_metadata(part)?;
        ensure!(!meta.file_type().is_symlink() && meta.uid() == 0 && meta.mode() & 0o022 == 0,
            "C01 Python runtime is not root protected");
    }
    Ok(())
}

fn protected_file(path: &Path) -> Result<PathBuf> {
    // Never canonicalize away an unchecked lookup hop. Directory aliases are
    // refused, including intermediate components of a file-link target. Final
    // file links are common in distro stdlibs; inspect every link and ancestry.
    let mut path = path.to_owned();
    for _ in 0..40 {
        protected(path.parent().context("C01 runtime file has no parent")?)?;
        let meta = std::fs::symlink_metadata(&path)?;
        ensure!(meta.uid() == 0, "C01 runtime link/file is not root owned");
        if meta.file_type().is_symlink() {
            let target = std::fs::read_link(&path)?;
            path = path.parent().unwrap().join(target);
        } else {
            ensure!(meta.is_file() && meta.mode() & 0o022 == 0,
                "C01 runtime file is writable, special, or a directory alias");
            return Ok(path);
        }
    }
    anyhow::bail!("C01 runtime symlink chain is cyclic or too long")
}

fn protected_tree(path: &Path) -> Result<()> {
    protected(path)?;
    for entry in std::fs::read_dir(path)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            protected_tree(&entry.path())?;
        } else {
            protected_file(&entry.path())?;
        }
    }
    Ok(())
}

pub(crate) fn run() -> Result<()> {
    ensure!(std::env::args_os().len() == 2, "C01 supervisor accepts no arguments");
    ensure!(unsafe { libc::getuid() } == 0 && unsafe { libc::geteuid() } == 0 &&
        unsafe { libc::getgid() } == 0 && unsafe { libc::getegid() } == 0,
        "C01 supervisor requires root");
    ensure!(std::fs::read_dir("/proc/self/task")?.count() == 1,
        "C01 embedding must precede threads");
    ensure!(unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) } == 0,
        "C01 supervisor dump exclusion failed");
    // The interpreter and its extension loader may only see distro-owned code.
    let library = if cfg!(target_arch = "x86_64") {
        "/usr/lib/x86_64-linux-gnu/libpython3.13.so.1.0"
    } else if cfg!(target_arch = "aarch64") {
        "/usr/lib/aarch64-linux-gnu/libpython3.13.so.1.0"
    } else { anyhow::bail!("C01 embedded interpreter unavailable for this target") };
    let library = protected_file(Path::new(library))?;
    protected_tree(Path::new("/usr/lib/python3.13"))?;
    let library = std::fs::OpenOptions::new().read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC).open(library)?;
    ensure!(library.metadata()?.is_file(), "C01 interpreter must be regular");
    // Only the service-notification address and invocation correlation survive.
    // No PYTHON*, LD_*, HOME, locale, PATH or current-directory import surface.
    for (key, _) in std::env::vars_os() {
        if key != "NOTIFY_SOCKET" && key != "INVOCATION_ID" { std::env::remove_var(key); }
    }
    std::env::set_current_dir("/")?;
    let name = CString::new(format!("/proc/self/fd/{}", library.as_raw_fd()))?;
    unsafe {
        let handle = libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_GLOBAL);
        ensure!(!handle.is_null(), "C01 isolated interpreter load failed");
        let symbol = |name: &str| -> Result<*mut libc::c_void> {
            let name = CString::new(name)?;
            let value = libc::dlsym(handle, name.as_ptr());
            ensure!(!value.is_null(), "C01 interpreter ABI unavailable");
            Ok(value)
        };
        for flag in ["Py_IsolatedFlag", "Py_IgnoreEnvironmentFlag", "Py_NoSiteFlag", "Py_NoUserSiteDirectory", "Py_DontWriteBytecodeFlag"] {
            *symbol(flag)?.cast::<libc::c_int>() = 1;
        }
        // wchar_t is 32-bit on the supported Linux targets. These legacy stable
        // embedding APIs are retained by our exact 3.13 runtime dependency.
        let set_path: unsafe extern "C" fn(*const libc::wchar_t) = std::mem::transmute(symbol("Py_SetPath")?);
        let path: Vec<libc::wchar_t> = "/usr/lib/python3.13:/usr/lib/python3.13/lib-dynload\0"
            .chars().map(|c| c as libc::wchar_t).collect();
        set_path(path.as_ptr());
        let initialize: unsafe extern "C" fn(libc::c_int) = std::mem::transmute(symbol("Py_InitializeEx")?);
        initialize(0); // Children owns signals; Python must not install SIGINT.
        let run: unsafe extern "C" fn(*const libc::c_char, *mut libc::c_void) -> libc::c_int =
            std::mem::transmute(symbol("PyRun_SimpleStringFlags")?);
        let mut source = String::from("import sys, types\nassert sys.flags.isolated and sys.flags.no_site and sys.flags.ignore_environment\nassert sys.path == ['/usr/lib/python3.13', '/usr/lib/python3.13/lib-dynload']\n");
        for (name, text) in MODULES {
            source.push_str(&format!("m=types.ModuleType({0}); m.__file__='<embedded:'+{0}+'>'; sys.modules[{0}]=m; exec(compile({1},m.__file__,'exec'),m.__dict__)\n",
                serde_json::to_string(name)?, serde_json::to_string(text)?));
        }
        source.push_str("c01_supervisor=sys.modules['c01_supervisor']\nc01_supervisor.main()\n");
        let source = CString::new(source).context("invalid embedded supervisor source")?;
        let result = run(source.as_ptr(), std::ptr::null_mut());
        // Never dlclose an interpreter with extension modules. main() retains
        // every retirement owner before returning, including on startup failure.
        ensure!(result == 0, "C01 supervisor refused activation or stopped");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    #[test]
    fn runtime_layout_checks_all_import_paths_and_file_link_hops() {
        assert_eq!(std::env::var("ARCHY_TEST_ISOLATED").as_deref(), Ok("1"));
        assert_eq!(unsafe { libc::geteuid() }, 0);
        // /run is a private test mount. A /tmp ancestor would correctly fail
        // the production ancestry check before reaching the intended test case.
        let root = tempfile::tempdir_in("/run").unwrap();
        let library = root.path().join("stdlib");
        std::fs::create_dir(&library).unwrap();
        let package = library.join("json");
        let backing = root.path().join("backing");
        std::fs::create_dir(&backing).unwrap();
        let source = backing.join("__init__.py");
        std::fs::write(&source, b"# synthetic import code\n").unwrap();
        std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o666)).unwrap();
        symlink(&backing, &package).unwrap();
        assert!(protected_tree(&library).is_err(), "directory alias hid writable source");
        std::fs::rename(&source, backing.join("__init__.pyc")).unwrap();
        assert!(protected_tree(&library).is_err(), "directory alias hid writable bytecode");
        std::fs::remove_file(&package).unwrap();
        let safe = root.path().join("safe.py");
        std::fs::write(&safe, b"# protected fixture\n").unwrap();
        let mutable = root.path().join("mutable");
        std::fs::create_dir(&mutable).unwrap();
        std::fs::set_permissions(&mutable, std::fs::Permissions::from_mode(0o777)).unwrap();
        symlink(&safe, mutable.join("hop")).unwrap();
        let alias = library.join("module.py");
        symlink(mutable.join("hop"), &alias).unwrap();
        assert!(protected_tree(&library).is_err(), "mutable intermediate link was erased");
        std::fs::remove_file(&alias).unwrap();
        symlink(&safe, &alias).unwrap();
        assert!(protected_tree(&library).is_ok(), "protected file alias must remain supported");
        std::fs::remove_file(&alias).unwrap();
        symlink(&alias, &alias).unwrap();
        assert!(protected_tree(&library).is_err(), "cyclic file alias must fail finitely");
        std::fs::remove_file(&alias).unwrap();
        let hop = root.path().join("directory-hop");
        symlink(root.path(), &hop).unwrap();
        symlink(hop.join("safe.py"), &alias).unwrap();
        assert!(protected_tree(&library).is_err(), "intermediate directory alias must be refused");
    }
}
