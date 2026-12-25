//! The Windows sandbox of a session's process: an AppContainer of its own for each, of the less privileged kind. Windows keeps such a process from every file,
//! registry key, process and named object that does not say it lets AppContainers in, whoever its user is, so an app that runs
//! native code of its own reads neither the server's credentials nor its user's files.
//!
//! A session's process can:
//! - read what Windows leaves open to every AppContainer, the less privileged too: Windows itself, most of `Program Files` and
//!   the system's fonts;
//! - read much of the registry, some of its user's keys among it: the network needs `registryRead`, which opens them all;
//! - read the program of the session's process, and the app's folders (`folders`);
//! - read and write its own profile folder, where its temporary files and the engine's caches go too, and no other session's;
//! - connect to the internet. It reaches neither this machine nor the private addresses of its network, and nothing connects
//!   to it.
//!
//! What this leaves on the system: an access entry on each of the app's folders and on the program, unless every AppContainer
//! may read them already. The entry is for a capability made from the path, which only the sessions of a server of that app
//! hold, so it is added once and does not grow. The log says how to remove it. The container itself is taken off the system as
//! soon as its process has started, which goes on in it. One that a killed server left there is deleted by the next server of
//! the same user.

use std::ffi::{c_void, OsStr, OsString};
use std::io::{self, PipeReader, PipeWriter};
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::ExitStatusExt;
use std::path::{Component, Path, PathBuf};
use std::process::ExitStatus;
use std::ptr::null_mut;
use std::sync::{Mutex, PoisonError};

use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    LocalFree, SetHandleInformation, ERROR_FILE_NOT_FOUND, ERROR_INVALID_PARAMETER, ERROR_SUCCESS, HANDLE, HANDLE_FLAG_INHERIT,
    HLOCAL, WAIT_OBJECT_0, WAIT_TIMEOUT, WIN32_ERROR,
};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, ConvertStringSidToSidW, GetNamedSecurityInfoW,
    SetEntriesInAclW, SetNamedSecurityInfoW, EXPLICIT_ACCESS_W, GRANT_ACCESS, SDDL_REVISION_1, SE_FILE_OBJECT, TRUSTEE_IS_SID,
    TRUSTEE_W,
};
use windows::Win32::Security::Isolation::{CreateAppContainerProfile, DeleteAppContainerProfile};
use windows::Win32::Security::{
    EqualSid, FreeSid, GetAce, GetSecurityDescriptorDacl, GetTokenInformation, TokenUser, ACCESS_ALLOWED_ACE, ACE_HEADER, ACL,
    CONTAINER_INHERIT_ACE, DACL_SECURITY_INFORMATION, INHERIT_ONLY_ACE, NO_INHERITANCE, OBJECT_INHERIT_ACE,
    PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SECURITY_CAPABILITIES, SID_AND_ATTRIBUTES, TOKEN_QUERY,
    TOKEN_USER,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER, KEY_READ, RRF_RT_REG_SZ,
};
use windows::Win32::System::Threading::{
    CreateProcessW, DeleteProcThreadAttributeList, GetCurrentProcess, GetExitCodeProcess, InitializeProcThreadAttributeList,
    OpenProcess, OpenProcessToken, ResumeThread, TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject, CREATE_NO_WINDOW,
    CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, EXTENDED_STARTUPINFO_PRESENT, INFINITE, LPPROC_THREAD_ATTRIBUTE_LIST,
    PROCESS_INFORMATION, PROCESS_SYNCHRONIZE, PROC_THREAD_ATTRIBUTE_ALL_APPLICATION_PACKAGES_POLICY, PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROC_THREAD_ATTRIBUTE_JOB_LIST, PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, STARTF_USESTDHANDLES,
    STARTUPINFOEXW,
};

use crate::auth::hash;
use crate::{Auth, Options, WorkerCommand};

/// The rights to read and to run a file, `FILE_GENERIC_READ | FILE_GENERIC_EXECUTE` of winnt.h.
const READ_AND_RUN: u32 = 0x0012_00A9;
/// `FILE_READ_DATA`.
const READ: u32 = 0x1;
/// The rights to read, write and delete, and none to change who has them: what `icacls` calls M.
const MODIFY: u32 = 0x0013_01BF;
/// `SE_GROUP_ENABLED` of winnt.h.
const ENABLED: u32 = 0x4;
/// `ACCESS_ALLOWED_ACE_TYPE` of winnt.h.
const ALLOWED: u8 = 0;
/// `PROCESS_CREATION_ALL_APPLICATION_PACKAGES_OPT_OUT` of winbase.h.
const PROCESS_CREATION_ALL_APPLICATION_PACKAGES_OPT_OUT: u32 = 1;
/// The capability `internetClient`.
const INTERNET: &str = "S-1-15-3-1";
/// The capability `registryRead`, whose SID is made from its name. Without it the network does not start.
const REGISTRY: &str =
    "S-1-15-3-1024-1065365936-1281604716-3511738428-1654721687-432734479-3232135806-4053264122-3456934681";
/// Every AppContainer, those that opt out of what is open to `ALL APPLICATION PACKAGES` too, as a session's does.
const ANY_CONTAINER: &str = "S-1-15-2-2";

/// What the processes of one server are started with.
pub struct Sandbox {
    capabilities: Vec<Sid>,
    /// The user of this process, as a string.
    user: String,
}

impl Sandbox {
    /// Lets the sessions of a server with `options` read what they need. An error is a sandbox that cannot be set up, or that
    /// would not keep the server's secrets from them.
    pub fn new(options: &Options) -> io::Result<Self> {
        delete_left()?;
        let folders = folders(options)?;
        for secret in secrets(options) {
            keep_out(&secret, &folders)?;
        }
        let mut capabilities = vec![Sid::parse(INTERNET)?, Sid::parse(REGISTRY)?];
        for folder in &folders {
            capabilities.push(let_read(folder, std::slice::from_ref(folder))?);
        }
        let program = std::fs::canonicalize(&options.worker.program)
            .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", options.worker.program.display())))?;
        let mut files = vec![program.clone()];
        let beside = program.parent().and_then(|folder| std::fs::read_dir(folder).ok());
        let is_library = |file: &PathBuf| file.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("dll"));
        files.extend(beside.into_iter().flatten().flatten().map(|file| file.path()).filter(is_library));
        capabilities.push(let_read(&program, &files)?);
        Ok(Self { capabilities, user: this_user()? })
    }

    /// Starts `command` in a container of its own, held before its first instruction until `Contained::resume`. `profile` is the
    /// session's folder, still empty: the process may write there, and nothing else of the server's sessions may read it.
    /// It is in `job` from the first, so one that this server leaves held, by its end, ends with it. Returns the process with
    /// its stdin, stdout and stderr.
    pub fn start(
        &self,
        command: &WorkerCommand,
        mut env: Vec<(OsString, OsString)>,
        profile: &Path,
        job: BorrowedHandle<'_>,
    ) -> io::Result<(Contained, PipeWriter, PipeReader, PipeReader)> {
        let profile = plain(std::path::absolute(profile)?);
        let container = Container::create(std::process::id())?;
        self.give(&profile, &container.sid)?;
        // Windows names the folder of an AppContainer after the LOCALAPPDATA it is started with, and sets it, TEMP and TMP to it.
        std::fs::create_dir_all(profile.join("Packages").join(&container.name).join("AC").join("Temp"))?;
        for name in ["LOCALAPPDATA", "APPDATA", "USERPROFILE", "TEMP", "TMP"] {
            set(&mut env, name, profile.clone().into_os_string());
        }
        // It starts in another folder.
        if let Some(public) = env.iter().find(|(name, _)| name.eq_ignore_ascii_case(PUBLIC_DIR)).map(|(_, value)| value.clone()) {
            set(&mut env, PUBLIC_DIR, std::path::absolute(public)?.into_os_string());
        }
        spawn(command, env, &profile, &container.sid, &self.capabilities, job)
    }

    /// Makes `folder` one that this user, the system and `container` alone can use, whatever the folder above it says.
    fn give(&self, folder: &Path, container: &Sid) -> io::Result<()> {
        let full = ["SY", "BA", &self.user].map(|who| format!("(A;OICI;FA;;;{who})")).concat();
        let text = wide(format!("D:P{full}(A;OICI;{MODIFY:#x};;;{})", container.text()?))?;
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        // SAFETY: the text ends with a zero, and the descriptor is freed by `Local` after its list, which is in it, is used.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(PCWSTR(text.as_ptr()), SDDL_REVISION_1, &mut descriptor, None)?;
            let descriptor = Local(descriptor.0);
            let (mut present, mut defaulted, mut acl) = (false.into(), false.into(), null_mut());
            GetSecurityDescriptorDacl(PSECURITY_DESCRIPTOR(descriptor.0), &mut present, &mut acl, &mut defaulted)?;
            let what = DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION;
            let name = wide(folder)?;
            let none = PSID::default();
            checked(SetNamedSecurityInfoW(PCWSTR(name.as_ptr()), SE_FILE_OBJECT, what, none, none, Some(acl), None))
        }
        .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", folder.display())))
    }
}

/// The variable with the folder of the app's fonts and images.
const PUBLIC_DIR: &str = "RACT_PUBLIC_DIR";

fn set(env: &mut Vec<(OsString, OsString)>, name: &str, value: OsString) {
    env.retain(|(other, _)| !other.eq_ignore_ascii_case(name));
    env.push((name.into(), value));
}

/// The folders that a session's process looks for the app's files in, as `ract_dom::find_asset` does, that are there. What it
/// would find right in the folder above the app's is left out: that folder may hold anything.
fn folders(options: &Options) -> io::Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    if let Some(public) = std::env::var_os(PUBLIC_DIR) {
        let public = std::path::absolute(public)?;
        if let Some(parent) = public.parent() {
            found.extend(["dist-ract", "dist", "public"].map(|name| parent.join(name)));
        }
        found.push(public);
    }
    found.extend(options.worker.args.iter().take(2).map(PathBuf::from));
    let mut folders: Vec<PathBuf> = Vec::new();
    for folder in found.iter().filter(|folder| folder.is_dir()) {
        let folder = std::fs::canonicalize(folder)?;
        if !folder.components().any(|part| matches!(part, Component::Normal(_))) {
            return Err(io::Error::other(format!("the app's folder {} is a whole drive", folder.display())));
        }
        if !folders.iter().any(|other| folder.starts_with(other)) {
            folders.retain(|other| !other.starts_with(&folder));
            folders.push(folder);
        }
    }
    Ok(folders)
}

/// The files and folders of the server that no session may read.
fn secrets(options: &Options) -> Vec<PathBuf> {
    let tokens = match &options.auth {
        Auth::Tokens(file) => Some(file.clone()),
        _ => None,
    };
    tokens.into_iter().chain(options.tls.as_ref().map(|tls| tls.key.clone())).chain(options.state_dir.clone()).collect()
}

/// An error if a session could read `secret`: because of where it is, or because every AppContainer can.
fn keep_out(secret: &Path, folders: &[PathBuf]) -> io::Result<()> {
    // One that is not there is an error of whoever reads it.
    let Ok(file) = std::fs::canonicalize(secret) else {
        return Ok(());
    };
    let why = if let Some(folder) = folders.iter().find(|folder| file.starts_with(folder)) {
        format!("it is in {}, a folder of the app", folder.display())
    } else if allows(&file, &Sid::parse(ANY_CONTAINER)?, READ, false)? {
        "its access list lets every AppContainer in".to_string()
    } else {
        return Ok(());
    };
    Err(io::Error::other(format!("the app could read {}: {why}. Move it to a folder of its own", secret.display())))
}

/// Lets whoever has the capability it returns read `paths`, files or folders with what is in them. The capability is made from
/// the path `of`, so it is the same each time.
fn let_read(of: &Path, paths: &[PathBuf]) -> io::Result<Sid> {
    /// One at a time, since each reads a list and writes it back.
    static LISTS: Mutex<()> = Mutex::new(());
    let _one = LISTS.lock().unwrap_or_else(PoisonError::into_inner);
    let digest = hash(format!("ract-server reads {}", of.to_string_lossy().to_lowercase()));
    let words = digest.chunks_exact(4).map(|word| u32::from_le_bytes([word[0], word[1], word[2], word[3]]));
    let capability = Sid::parse(&words.fold("S-1-15-3-1024".to_string(), |sid, word| format!("{sid}-{word}")))?;
    let any = Sid::parse(ANY_CONTAINER)?;
    for path in paths {
        let failed = |e: io::Error| {
            io::Error::new(e.kind(), format!("{}: the sessions cannot be let read it: {e}", plain(path.clone()).display()))
        };
        let is_folder = path.is_dir();
        let has = |sid: &Sid| allows(path, sid, READ_AND_RUN, is_folder).map_err(failed);
        if !has(&any)? && !has(&capability)? {
            allow(path, &capability, is_folder).map_err(failed)?;
            let (path, sid) = (plain(path.clone()), capability.text()?);
            eprintln!(
                "ract-server: sandbox: {} can now be read by the sessions of this app (to undo: icacls \"{}\" /remove *{sid})",
                path.display(),
                path.display(),
            );
        }
    }
    Ok(capability)
}

/// Whether the access list of `path` gives `sid` all the `rights`, by one entry and, `with_all_in_it`, for what is in it too.
fn allows(path: &Path, sid: &Sid, rights: u32, with_all_in_it: bool) -> io::Result<bool> {
    let (acl, _descriptor) = access_list(path)?;
    if acl.is_null() {
        // No list is no limit.
        return Ok(true);
    }
    // SAFETY: the list is in the descriptor, which is freed last. Each entry begins with its header, and one that allows has the
    // layout of `ACCESS_ALLOWED_ACE`, with the SID in place of its last field.
    unsafe {
        for index in 0..u32::from((*acl).AceCount) {
            let mut entry = null_mut();
            GetAce(acl, index, &mut entry)?;
            let header = *entry.cast::<ACE_HEADER>();
            let flags = u32::from(header.AceFlags);
            let both = (OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE).0;
            if header.AceType != ALLOWED || flags & INHERIT_ONLY_ACE.0 != 0 || (with_all_in_it && flags & both != both) {
                continue;
            }
            let entry = entry.cast::<ACCESS_ALLOWED_ACE>();
            let whose = PSID((&raw mut (*entry).SidStart).cast());
            if (*entry).Mask & rights == rights && EqualSid(whose, sid.as_psid()).is_ok() {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Adds an entry to the access list of `path`, and to what is in it if it is a folder.
fn allow(path: &Path, sid: &Sid, is_folder: bool) -> io::Result<()> {
    let (acl, _descriptor) = access_list(path)?;
    let entry = EXPLICIT_ACCESS_W {
        grfAccessPermissions: READ_AND_RUN,
        grfAccessMode: GRANT_ACCESS,
        grfInheritance: if is_folder { OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE } else { NO_INHERITANCE },
        Trustee: TRUSTEE_W { TrusteeForm: TRUSTEE_IS_SID, ptstrName: PWSTR(sid.as_psid().0.cast()), ..Default::default() },
    };
    let name = wide(path)?;
    let mut longer = null_mut();
    // SAFETY: the old list lives in the descriptor, the new one is freed by `Local`, and the SID outlives both calls.
    unsafe {
        checked(SetEntriesInAclW(Some(&[entry]), Some(acl), &mut longer))?;
        let longer = Local(longer.cast());
        let (none, list) = (PSID::default(), Some(longer.0.cast_const().cast()));
        checked(SetNamedSecurityInfoW(PCWSTR(name.as_ptr()), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION, none, none, list, None))
    }
}

/// The access list of `path`, null for none, which is in the descriptor that comes with it.
fn access_list(path: &Path) -> io::Result<(*mut ACL, Local)> {
    let name = wide(path)?;
    let (mut acl, mut descriptor) = (null_mut(), PSECURITY_DESCRIPTOR::default());
    // SAFETY: the name ends with a zero, and the call writes to the two places. The descriptor is freed by `Local`.
    unsafe {
        let name = PCWSTR(name.as_ptr());
        let list = Some(&raw mut acl);
        checked(GetNamedSecurityInfoW(name, SE_FILE_OBJECT, DACL_SECURITY_INFORMATION, None, None, list, None, &mut descriptor))?;
    }
    Ok((acl, Local(descriptor.0)))
}

/// The profile of an AppContainer, which the system keeps until this is dropped. A process needs it to start, and not after.
struct Container {
    name: String,
    sid: Sid,
}

impl Container {
    /// `server` is the process ID of this server, for the next one to know what a server that was killed left.
    fn create(server: u32) -> io::Result<Self> {
        let mut random = [0; 16];
        getrandom::getrandom(&mut random).map_err(|e| io::Error::other(e.to_string()))?;
        let name = format!("{CONTAINERS}{server}-{:032x}", u128::from_le_bytes(random));
        let text = wide(&name)?;
        let text = PCWSTR(text.as_ptr());
        // SAFETY: the names end with a zero, and the SID is copied before it is freed.
        let sid = unsafe {
            let sid = CreateAppContainerProfile(text, text, text, None)
                .map_err(|e| io::Error::other(format!("the system makes no AppContainer: {e}")))?;
            let copy = Sid::copy(sid);
            FreeSid(sid);
            copy
        };
        Ok(Self { name, sid: sid? })
    }
}

impl Drop for Container {
    fn drop(&mut self) {
        let Ok(name) = wide(&self.name) else { return };
        // SAFETY: the name ends with a zero.
        if let Err(e) = unsafe { DeleteAppContainerProfile(PCWSTR(name.as_ptr())) } {
            eprintln!("ract-server: the AppContainer {} could not be deleted: {e}", self.name);
        }
    }
}

/// What the name of every container begins with. The process ID of its server and a random number follow.
const CONTAINERS: &str = "ract-session-";

/// Deletes the containers of the servers that were killed between making one and deleting it.
fn delete_left() -> io::Result<()> {
    for name in containers()? {
        let server = name[CONTAINERS.len()..].split('-').next().and_then(|id| id.parse().ok());
        if server.is_some_and(|server| !is_running(server)) {
            drop(Container { name, sid: Sid(Vec::new()) });
        }
    }
    Ok(())
}

/// The names of the containers of this user's servers.
fn containers() -> io::Result<Vec<String>> {
    const MAPPINGS: &str = r"Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppContainer\Mappings";
    let (path, moniker) = (wide(MAPPINGS)?, wide("Moniker")?);
    let mut found = Vec::new();
    // SAFETY: the names end with a zero, each call writes no more than the size it is given, and the key is closed once.
    unsafe {
        let mut mappings = HKEY::default();
        match RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(path.as_ptr()), 0, KEY_READ, &mut mappings) {
            ERROR_FILE_NOT_FOUND => return Ok(found),
            result => checked(result)?,
        }
        for index in 0.. {
            let mut key = [0u16; 256];
            let mut length = key.len() as u32;
            let key_name = PWSTR(key.as_mut_ptr());
            if RegEnumKeyExW(mappings, index, key_name, &mut length, None, PWSTR::null(), None, None) != ERROR_SUCCESS {
                break;
            }
            let mut name = [0u16; 256];
            let mut bytes = size_of_val(&name) as u32;
            let (key, value, name_at) = (PCWSTR(key.as_ptr()), PCWSTR(moniker.as_ptr()), Some(name.as_mut_ptr().cast()));
            if RegGetValueW(mappings, key, value, RRF_RT_REG_SZ, None, name_at, Some(&mut bytes)) == ERROR_SUCCESS {
                let name = String::from_utf16_lossy(&name[..(bytes as usize / 2).saturating_sub(1)]);
                if name.starts_with(CONTAINERS) {
                    found.push(name);
                }
            }
        }
        checked(RegCloseKey(mappings))?;
    }
    Ok(found)
}

/// Whether there is a process `id`. One that may not be asked is there.
fn is_running(id: u32) -> bool {
    // SAFETY: the handle is owned as soon as it is open.
    unsafe {
        match OpenProcess(PROCESS_SYNCHRONIZE, false, id) {
            Ok(process) => {
                let _open = OwnedHandle::from_raw_handle(process.0);
                WaitForSingleObject(process, 0) == WAIT_TIMEOUT
            }
            Err(e) => e.code() != ERROR_INVALID_PARAMETER.to_hresult(),
        }
    }
}

/// A security identifier, in memory that is its own and aligned as the system wants it.
struct Sid(Vec<u32>);

impl Sid {
    fn parse(text: &str) -> io::Result<Self> {
        let text = wide(text)?;
        let mut sid = PSID::default();
        // SAFETY: the text ends with a zero, and the SID is copied before `Local` frees it.
        unsafe {
            ConvertStringSidToSidW(PCWSTR(text.as_ptr()), &mut sid)?;
            let _freed = Local(sid.0);
            Self::copy(sid)
        }
    }

    /// # Safety
    /// `sid` is a valid SID.
    unsafe fn copy(sid: PSID) -> io::Result<Self> {
        use windows::Win32::Security::{CopySid, GetLengthSid};
        unsafe {
            let bytes = GetLengthSid(sid);
            let mut copy = vec![0u32; bytes.div_ceil(4) as usize];
            CopySid(bytes, PSID(copy.as_mut_ptr().cast()), sid)?;
            Ok(Self(copy))
        }
    }

    /// For calls that only read it, for all that the type is a mutable pointer.
    fn as_psid(&self) -> PSID {
        PSID(self.0.as_ptr().cast_mut().cast())
    }

    fn text(&self) -> io::Result<String> {
        let mut text = PWSTR::null();
        // SAFETY: the call writes a string that ends with a zero, which is read before `Local` frees it.
        unsafe {
            ConvertSidToStringSidW(self.as_psid(), &mut text)?;
            let _freed = Local(text.0.cast());
            text.to_string().map_err(io::Error::other)
        }
    }
}

fn this_user() -> io::Result<String> {
    // SAFETY: the token is owned as soon as it is open. The second call writes no more than the size it is given, in a buffer
    // aligned for the structure it begins with, and the SID in it is copied while the buffer lives.
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)?;
        let _open = OwnedHandle::from_raw_handle(token.0);
        let mut size = 0;
        let mut user = [0u64; 32];
        GetTokenInformation(token, TokenUser, Some(user.as_mut_ptr().cast()), size_of_val(&user) as u32, &mut size)?;
        Sid::copy((*user.as_ptr().cast::<TOKEN_USER>()).User.Sid)?.text()
    }
}

/// Memory of the system's local heap, freed when dropped.
struct Local(*mut c_void);

impl Drop for Local {
    fn drop(&mut self) {
        // SAFETY: it came from a call that says to free it so, and is freed once.
        unsafe { LocalFree(HLOCAL(self.0)) };
    }
}

fn checked(result: WIN32_ERROR) -> io::Result<()> {
    if result.0 == 0 { Ok(()) } else { Err(io::Error::from_raw_os_error(result.0 as i32)) }
}

/// `text` in UTF-16, with a zero at its end and nowhere else.
fn wide(text: impl AsRef<OsStr>) -> io::Result<Vec<u16>> {
    let mut wide: Vec<u16> = text.as_ref().encode_wide().collect();
    if wide.contains(&0) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "a zero in a name"));
    }
    wide.push(0);
    Ok(wide)
}

/// `path` without the `\\?\` that `canonicalize` puts before a drive: not every program takes it, and no person writes it.
fn plain(path: PathBuf) -> PathBuf {
    let shorter = path.to_str().and_then(|text| text.strip_prefix(r"\\?\")).filter(|rest| rest.as_bytes().get(1) == Some(&b':'));
    shorter.map(PathBuf::from).unwrap_or(path)
}

/// A process in a container.
pub struct Contained {
    process: OwnedHandle,
    id: u32,
    /// The thread that waits for `resume`.
    held: Option<OwnedHandle>,
}

impl Contained {
    pub fn id(&self) -> u32 {
        self.id
    }

    fn handle(&self) -> HANDLE {
        HANDLE(self.process.as_raw_handle())
    }

    /// Lets the process run.
    pub fn resume(&mut self) -> io::Result<()> {
        // SAFETY: the handle is of the process's first thread, and open.
        match self.held.take().map(|thread| unsafe { ResumeThread(HANDLE(thread.as_raw_handle())) }) {
            Some(u32::MAX) => Err(io::Error::last_os_error()),
            _ => Ok(()),
        }
    }

    pub fn try_wait(&self) -> io::Result<Option<ExitStatus>> {
        self.wait_for(0)
    }

    pub fn wait(&self) -> io::Result<()> {
        self.wait_for(INFINITE).map(drop)
    }

    fn wait_for(&self, milliseconds: u32) -> io::Result<Option<ExitStatus>> {
        // SAFETY: the handle is open for as long as `self`.
        unsafe {
            match WaitForSingleObject(self.handle(), milliseconds) {
                WAIT_OBJECT_0 => {
                    let mut code = 0;
                    GetExitCodeProcess(self.handle(), &mut code)?;
                    Ok(Some(ExitStatus::from_raw(code)))
                }
                WAIT_TIMEOUT => Ok(None),
                _ => Err(io::Error::last_os_error()),
            }
        }
    }

    pub fn kill(&self) -> io::Result<()> {
        // SAFETY: the handle is open for as long as `self`.
        Ok(unsafe { TerminateProcess(self.handle(), 1) }?)
    }
}

fn spawn(
    command: &WorkerCommand,
    env: Vec<(OsString, OsString)>,
    folder: &Path,
    container: &Sid,
    capabilities: &[Sid],
    job: BorrowedHandle<'_>,
) -> io::Result<(Contained, PipeWriter, PipeReader, PipeReader)> {
    /// The ends of the pipes can be inherited by any process that starts meanwhile, and these are the ones this server starts.
    static ENDS: Mutex<()> = Mutex::new(());

    let program = wide(std::path::absolute(&command.program)?)?;
    let mut line = command_line(command)?;
    let environment = environment_block(env)?;
    let folder = wide(folder)?;
    let mut capabilities: Vec<_> =
        capabilities.iter().map(|sid| SID_AND_ATTRIBUTES { Sid: sid.as_psid(), Attributes: ENABLED }).collect();
    let security = SECURITY_CAPABILITIES {
        AppContainerSid: container.as_psid(),
        Capabilities: capabilities.as_mut_ptr(),
        CapabilityCount: capabilities.len() as u32,
        Reserved: 0,
    };

    let _one = ENDS.lock().unwrap_or_else(PoisonError::into_inner);
    let (its_stdin, stdin) = io::pipe()?;
    let (stdout, its_stdout) = io::pipe()?;
    let (stderr, its_stderr) = io::pipe()?;
    let ends = [its_stdin.as_raw_handle(), its_stdout.as_raw_handle(), its_stderr.as_raw_handle()].map(HANDLE);
    for end in ends {
        // SAFETY: the handle is of a pipe that is open.
        unsafe { SetHandleInformation(end, HANDLE_FLAG_INHERIT.0, HANDLE_FLAG_INHERIT) }?;
    }

    let job = HANDLE(job.as_raw_handle());
    let opt_out = PROCESS_CREATION_ALL_APPLICATION_PACKAGES_OPT_OUT;
    let mut attributes = Attributes::new(4)?;
    // SAFETY: `security`, what it points to, `ends`, `opt_out` and `job` outlive the list of attributes, which is used in this function only.
    unsafe {
        attributes.set(PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, &security)?;
        attributes.set(PROC_THREAD_ATTRIBUTE_HANDLE_LIST, &ends)?;
        attributes.set(PROC_THREAD_ATTRIBUTE_ALL_APPLICATION_PACKAGES_POLICY, &opt_out)?;
        attributes.set(PROC_THREAD_ATTRIBUTE_JOB_LIST, &job)?;
    }
    let mut start = STARTUPINFOEXW { lpAttributeList: attributes.list(), ..Default::default() };
    start.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    start.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    [start.StartupInfo.hStdInput, start.StartupInfo.hStdOutput, start.StartupInfo.hStdError] = ends;
    let flags = CREATE_NO_WINDOW | CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT | EXTENDED_STARTUPINFO_PRESENT;
    let mut started = PROCESS_INFORMATION::default();
    // SAFETY: every string and block ends as the call wants and outlives it, the command line can be written to, and
    // STARTUPINFOEXW begins with the STARTUPINFOW, whose size says that it is the longer one. The handles are owned at once.
    let process = unsafe {
        CreateProcessW(
            PCWSTR(program.as_ptr()),
            PWSTR(line.as_mut_ptr()),
            None,
            None,
            true,
            flags,
            Some(environment.as_ptr().cast()),
            PCWSTR(folder.as_ptr()),
            &start.StartupInfo,
            &mut started,
        )?;
        Contained {
            process: OwnedHandle::from_raw_handle(started.hProcess.0),
            id: started.dwProcessId,
            held: Some(OwnedHandle::from_raw_handle(started.hThread.0)),
        }
    };
    Ok((process, stdin, stdout, stderr))
}

/// The list of attributes of a process to be started.
struct Attributes(Vec<usize>);

impl Attributes {
    fn new(count: u32) -> io::Result<Self> {
        let mut bytes = 0;
        // SAFETY: the first call fails and writes the size that the second needs, which is given memory of that size.
        unsafe {
            let _ = InitializeProcThreadAttributeList(LPPROC_THREAD_ATTRIBUTE_LIST::default(), count, 0, &mut bytes);
            let mut memory = vec![0usize; bytes.div_ceil(size_of::<usize>())];
            InitializeProcThreadAttributeList(LPPROC_THREAD_ATTRIBUTE_LIST(memory.as_mut_ptr().cast()), count, 0, &mut bytes)?;
            Ok(Self(memory))
        }
    }

    fn list(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        LPPROC_THREAD_ATTRIBUTE_LIST(self.0.as_mut_ptr().cast())
    }

    /// # Safety
    /// `value` is what the attribute takes, and outlives the use of the list.
    unsafe fn set<T>(&mut self, attribute: u32, value: &T) -> io::Result<()> {
        let value = Some((&raw const *value).cast());
        Ok(unsafe { UpdateProcThreadAttribute(self.list(), 0, attribute as usize, value, size_of::<T>(), None, None) }?)
    }
}

impl Drop for Attributes {
    fn drop(&mut self) {
        // SAFETY: the list was initialized, and is not used again.
        unsafe { DeleteProcThreadAttributeList(self.list()) };
    }
}

/// The program and its arguments as one line, quoted so that the program finds the same arguments in it.
fn command_line(command: &WorkerCommand) -> io::Result<Vec<u16>> {
    const QUOTE: u16 = b'"' as u16;
    const BACKSLASH: u16 = b'\\' as u16;
    let mut line = Vec::new();
    for word in std::iter::once(command.program.as_os_str()).chain(command.args.iter().map(OsString::as_os_str)) {
        if !line.is_empty() {
            line.push(b' ' as u16);
        }
        line.push(QUOTE);
        let mut backslashes = 0;
        let word = wide(word)?;
        for unit in &word[..word.len() - 1] {
            // The backslashes before a quote are doubled, and the quote gets one of its own.
            if *unit == QUOTE {
                line.extend(std::iter::repeat_n(BACKSLASH, backslashes + 1));
            }
            backslashes = if *unit == BACKSLASH { backslashes + 1 } else { 0 };
            line.push(*unit);
        }
        line.extend(std::iter::repeat_n(BACKSLASH, backslashes));
        line.push(QUOTE);
    }
    line.push(0);
    Ok(line)
}

/// The variables as the system takes them: `NAME=value` each ended by a zero, in the order of their names, and one more zero.
fn environment_block(mut env: Vec<(OsString, OsString)>) -> io::Result<Vec<u16>> {
    env.sort_by_cached_key(|(name, _)| name.to_string_lossy().to_uppercase());
    let mut block = Vec::new();
    for (name, value) in env {
        let mut entry = name;
        entry.push("=");
        entry.push(value);
        block.extend(wide(entry)?);
    }
    block.push(0);
    Ok(block)
}

#[cfg(test)]
mod tests {
    use std::os::windows::process::CommandExt;

    use super::*;
    use crate::job::Job;

    #[test]
    fn the_containers_of_a_killed_server_are_deleted_and_those_of_a_running_one_are_not() {
        let mut ended = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--list")
            .stdout(std::process::Stdio::null())
            .creation_flags(CREATE_NO_WINDOW.0)
            .spawn()
            .unwrap();
        ended.wait().unwrap();
        // It is known by its handle, still open, so no other process has its ID.
        let left = Container::create(ended.id()).unwrap();
        let used = Container::create(std::process::id()).unwrap();
        let left = std::mem::ManuallyDrop::new(left);
        assert!(containers().unwrap().contains(&left.name));
        delete_left().unwrap();
        let there = containers().unwrap();
        assert!(!there.contains(&left.name) && there.contains(&used.name), "{there:?}");
    }

    #[test]
    fn a_process_that_was_never_let_run_ends_with_its_job() {
        let profile = std::env::temp_dir().join(format!("ract-held-{}", std::process::id()));
        std::fs::create_dir_all(&profile).unwrap();
        let sandbox = Sandbox { capabilities: vec![Sid::parse(INTERNET).unwrap()], user: this_user().unwrap() };
        let command = WorkerCommand { program: std::env::current_exe().unwrap(), args: vec!["--list".into()] };
        let job = Job::new(0).unwrap();
        let (process, ..) = sandbox.start(&command, std::env::vars_os().collect(), &profile, job.as_handle()).unwrap();
        assert!(process.try_wait().unwrap().is_none());
        drop(job);
        let ended = process.wait_for(10_000).unwrap();
        let _ = process.kill();
        std::fs::remove_dir_all(&profile).unwrap();
        assert!(ended.is_some(), "it is held for ever");
    }
}
