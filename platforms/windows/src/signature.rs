//! Who signed a program file, and whether an update may replace this copy on the strength of it.
//!
//! A release signed with a code-signing certificate says who published it in a way Windows can
//! check (Authenticode). Once this copy of Prism is signed, an update has to be signed by the
//! same publisher before it's installed, on top of matching the size and SHA-256 its release
//! lists. So getting into the GitHub account isn't enough by itself to push an update: the
//! update also has to carry that publisher's signature. A copy that isn't signed, such as a
//! build from source, has no publisher to hold an update to, and goes by the checksum alone.
//!
//! "The same publisher" is two things together: the name the certificate was issued to, and
//! the root authority that vouches for it. A certificate in the same name from some other
//! authority isn't the same publisher. Renewing a certificate keeps both, so updates carry on
//! across a renewal; moving to another authority or changing the name doesn't, and then the
//! new version has to be downloaded by hand. `docs/SIGNING.md` has the whole of it, and how
//! releases are signed.

use crate::util::wide_path;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use windows::Win32::Foundation::{GetLastError, HANDLE, HWND, INVALID_HANDLE_VALUE, TRUST_E_NOSIGNATURE, TRUST_E_PROVIDER_UNKNOWN, TRUST_E_SUBJECT_FORM_UNKNOWN};
use windows::Win32::Security::Cryptography::{CERT_X500_NAME_STR, CertNameToStrW, X509_ASN_ENCODING};
use windows::Win32::Security::WinTrust::{
    WINTRUST_ACTION_GENERIC_VERIFY_V2, WINTRUST_DATA, WINTRUST_DATA_0, WINTRUST_FILE_INFO, WTD_CHOICE_FILE, WTD_REVOCATION_CHECK_NONE,
    WTD_REVOKE_NONE, WTD_STATEACTION_CLOSE, WTD_STATEACTION_VERIFY, WTD_UI_NONE, WTHelperGetProvCertFromChain,
    WTHelperGetProvSignerFromChain, WTHelperProvDataFromStateData, WinVerifyTrust,
};
use windows::core::PCWSTR;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Signature {
    /// Not signed at all.
    Unsigned,
    /// Signed, the file is as it was when signed, and the certificate leads back to an
    /// authority Windows trusts. `subject` is who the certificate was issued to, as it says:
    /// "CN=…, O=…, C=…". `authority` is which root authority that was: the SHA-256 of its
    /// certificate, in hex.
    Signed { subject: String, authority: String },
    /// There is a signature, but it doesn't hold here: the file was changed after signing, the
    /// certificate isn't one Windows trusts, or this computer couldn't check it.
    Invalid,
}

/// Who signed the file at `path`, as it is at this moment.
pub fn of(path: &Path) -> Signature {
    match std::fs::File::open(path) {
        Ok(file) => of_open(&file, path),
        // A file that can't be read isn't taken for unsigned: nothing vouches for it at all.
        Err(_) => Signature::Invalid,
    }
}

/// Who signed `file`, which was opened from `path`. Windows reads what's behind the handle, so
/// the answer is about that file whatever is at the path by now. A caller that keeps the file
/// open in a way that stops it being written to has an answer that stays true of it for as long
/// as it's held.
///
/// Whether the certificate has been revoked isn't asked. That would mean a call to the
/// certificate authority, which can hang an update on a slow connection and tells the authority
/// that this computer is updating Prism. Windows is left free to fetch a link missing from the
/// certificate's chain, though, as it does for any signed program: with that turned off as well,
/// a computer that hadn't yet met the authority's root would take a good signature for a bad one.
pub fn of_open(file: &std::fs::File, path: &Path) -> Signature {
    let path = wide_path(path);
    let mut info = WINTRUST_FILE_INFO {
        cbStruct: std::mem::size_of::<WINTRUST_FILE_INFO>() as u32,
        pcwszFilePath: PCWSTR(path.as_ptr()),
        hFile: HANDLE(file.as_raw_handle()),
        ..Default::default()
    };
    let mut data = WINTRUST_DATA {
        cbStruct: std::mem::size_of::<WINTRUST_DATA>() as u32,
        dwUIChoice: WTD_UI_NONE,
        fdwRevocationChecks: WTD_REVOKE_NONE,
        dwUnionChoice: WTD_CHOICE_FILE,
        Anonymous: WINTRUST_DATA_0 { pFile: &mut info },
        dwStateAction: WTD_STATEACTION_VERIFY,
        dwProvFlags: WTD_REVOCATION_CHECK_NONE,
        ..Default::default()
    };
    let mut policy = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    // No window: there's nobody to ask.
    let nobody = HWND(INVALID_HANDLE_VALUE.0);
    unsafe {
        let status = WinVerifyTrust(nobody, &mut policy, &mut data as *mut _ as *mut _);
        let reason = GetLastError().0;
        let signature = if status == 0 {
            // Trusted, so there is a signer. If Windows can't say who, it isn't taken on trust.
            signer(data.hWVTStateData).map_or(Signature::Invalid, |(subject, authority)| Signature::Signed { subject, authority })
        } else {
            unverified(status, reason, || carries_signature(file))
        };
        data.dwStateAction = WTD_STATEACTION_CLOSE;
        WinVerifyTrust(nobody, &mut policy, &mut data as *mut _ as *mut _);
        signature
    }
}

/// What it comes to when Windows didn't vouch for a file: not signed, or signed in a way that
/// doesn't hold. `status` is what `WinVerifyTrust` gave back, and `reason` the error it left.
/// `carries` says whether the file has a signature inside it at all (see [`carries_signature`]),
/// and is only asked when it matters.
///
/// Windows saying it found nothing to check isn't enough to call a file unsigned. It says the
/// same when its own signature checking isn't working, and a signed copy of Prism that took that
/// for "not signed" would let an unsigned update in. So a program that does carry a signature
/// is never read as unsigned: if Windows couldn't make the signature out, it doesn't hold here.
fn unverified(status: i32, reason: u32, carries: impl FnOnce() -> Option<bool>) -> Signature {
    // The ways Windows says "nothing here is signed": no signature, or not a kind of file that
    // carries one.
    let nothing_signed = [TRUST_E_NOSIGNATURE, TRUST_E_SUBJECT_FORM_UNKNOWN, TRUST_E_PROVIDER_UNKNOWN];
    let found_nothing = if status == TRUST_E_NOSIGNATURE.0 {
        // "No signature" also covers a file that couldn't be looked at. The reason says which.
        nothing_signed.iter().any(|e| e.0 as u32 == reason)
    } else {
        nothing_signed.iter().any(|e| e.0 == status)
    };
    // Not signed only if the file could be read and has nothing in it. If it couldn't be read,
    // there's no saying, and that isn't taken on trust either.
    if found_nothing && carries() == Some(false) { Signature::Unsigned } else { Signature::Invalid }
}

/// Whether `file` is a Windows program with a signature inside it, whatever that signature is
/// worth: whether its header lists a certificate table. This is read from the file itself and
/// asks nothing of Windows' signature checking. A file that isn't a program carries none.
/// `None` only if the file can't be read, which is not knowing either way.
fn carries_signature(file: &std::fs::File) -> Option<bool> {
    use std::os::windows::fs::FileExt;
    // Whether all of `into` was there to read. Less is a file that ends first: not a program.
    let read = |at: u64, into: &mut [u8]| file.seek_read(into, at).ok().map(|n| n == into.len());
    let u32_at = |bytes: &[u8], at: usize| u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
    // The old DOS header, which says where the real one starts.
    let mut dos = [0u8; 0x40];
    if !read(0, &mut dos)? || !dos.starts_with(b"MZ") {
        return Some(false);
    }
    let pe = u64::from(u32_at(&dos, 0x3c));
    // "PE\0\0", a header of 20 bytes, and then the one the tables are listed in, which starts
    // by saying which of two layouts it has: 32-bit or 64-bit.
    let mut start = [0u8; 26];
    if !read(pe, &mut start)? || !start.starts_with(b"PE\0\0") {
        return Some(false);
    }
    let optional = pe + 24;
    let tables: u64 = match u16::from_le_bytes([start[24], start[25]]) {
        0x10b => 96,
        0x20b => 112,
        _ => return Some(false),
    };
    // How many tables it lists, just before the list. The certificate table is the fifth.
    let mut count = [0u8; 4];
    if !read(optional + tables - 4, &mut count)? || u32::from_le_bytes(count) < 5 {
        return Some(false);
    }
    // Each entry is where the table is and how big. With nothing signed, both are zero, so
    // either one set is taken for a signature.
    let mut entry = [0u8; 8];
    if !read(optional + tables + 4 * 8, &mut entry)? {
        return Some(false);
    }
    Some(u32_at(&entry, 0) != 0 || u32_at(&entry, 4) != 0)
}

/// From a verification that passed: who the signing certificate was issued to, and which root
/// authority its chain ends at.
unsafe fn signer(state: HANDLE) -> Option<(String, String)> {
    unsafe {
        let provider = WTHelperProvDataFromStateData(state);
        if provider.is_null() {
            return None;
        }
        let signer = WTHelperGetProvSignerFromChain(provider, 0, false, 0);
        let links = signer.as_ref()?.csCertChain;
        // The first certificate in the signer's chain is the one that signed.
        let cert = WTHelperGetProvCertFromChain(signer, 0);
        let context = cert.as_ref()?.pCert.as_ref()?;
        let name = &context.pCertInfo.as_ref()?.Subject;
        let len = CertNameToStrW(X509_ASN_ENCODING, name, CERT_X500_NAME_STR, None);
        let mut text = vec![0u16; len as usize];
        CertNameToStrW(X509_ASN_ENCODING, name, CERT_X500_NAME_STR, Some(&mut text));
        let text = String::from_utf16_lossy(&text);
        let subject = text.trim_end_matches('\0').trim();
        // The last is the root that Windows trusted the rest on the strength of. A certificate
        // that vouches for itself, as a test one does, is both.
        let root = WTHelperGetProvCertFromChain(signer, links.checked_sub(1)?).as_ref()?;
        if !root.fSelfSigned.as_bool() {
            // The chain stops short of a root, so there's no saying which authority this is.
            return None;
        }
        let root = root.pCert.as_ref()?;
        let authority = crate::update::sha256_hex(std::slice::from_raw_parts(root.pbCertEncoded, root.cbCertEncoded as usize))?;
        (!subject.is_empty()).then(|| (subject.to_string(), authority))
    }
}

/// Who signed this copy of Prism. Worked out once.
pub fn own() -> &'static Signature {
    static OWN: std::sync::OnceLock<Signature> = std::sync::OnceLock::new();
    // If Windows won't say where this copy is, there's no telling whether it's signed, which
    // isn't the same as knowing it's not: it's held to the stricter rule, and updates nothing.
    OWN.get_or_init(|| std::env::current_exe().map_or(Signature::Invalid, |exe| of(&exe)))
}

/// Whether a downloaded update may be installed, going by who signed this copy (`own`) and who
/// signed the update (`new`). The update has already matched its release's size and SHA-256.
pub fn update_allowed(own: &Signature, new: &Signature) -> Result<(), &'static str> {
    match (own, new) {
        // A signature that doesn't hold is never run, whoever is asking.
        (_, Signature::Invalid) => Err("The update's signature doesn't check out, so it wasn't installed. Download it from Prism's releases page instead."),
        // This copy is signed, but this computer can't confirm by whom, so there's no telling
        // whether the update comes from the same publisher. Treating it as an unsigned copy
        // would let an unsigned update in.
        (Signature::Invalid, _) => {
            Err("This copy of Prism's own signature couldn't be checked on this computer, so the update wasn't installed. Download it from Prism's releases page instead.")
        }
        // The same name, vouched for by the same authority.
        (Signature::Signed { .. }, Signature::Signed { .. }) if own == new => Ok(()),
        (Signature::Signed { subject: mine, .. }, Signature::Signed { subject: theirs, .. }) if mine == theirs => {
            Err("The update is signed in the same name as this copy of Prism but under a different certificate authority, so it wasn't installed. Download it from Prism's releases page instead.")
        }
        (Signature::Signed { .. }, Signature::Signed { .. }) => {
            Err("The update is signed by a different publisher than this copy of Prism, so it wasn't installed. Download it from Prism's releases page instead.")
        }
        (Signature::Signed { .. }, Signature::Unsigned) => {
            Err("The update isn't signed and this copy of Prism is, so it wasn't installed. Download it from Prism's releases page instead.")
        }
        // This copy has no publisher to hold the update to. A signed update is welcome: it's how
        // an unsigned copy becomes a signed one.
        (Signature::Unsigned, Signature::Unsigned | Signature::Signed { .. }) => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signed(subject: &str) -> Signature {
        signed_under(subject, "an authority")
    }

    fn signed_under(subject: &str, authority: &str) -> Signature {
        Signature::Signed { subject: subject.into(), authority: authority.into() }
    }

    #[test]
    fn a_signed_copy_only_takes_updates_from_its_own_publisher() {
        let me = signed("CN=Beroris, O=Beroris, C=US");
        assert_eq!(update_allowed(&me, &me.clone()), Ok(()));
        assert!(update_allowed(&me, &signed("CN=Someone Else, C=US")).is_err());
        // Close isn't the same.
        assert!(update_allowed(&me, &signed("CN=Beroris, O=Beroris Ltd, C=US")).is_err());
        // Nor is the same name on a certificate from somewhere else: anyone can ask another
        // authority for a certificate in a name like this one.
        let same_name_elsewhere = signed_under("CN=Beroris, O=Beroris, C=US", "another authority");
        assert!(update_allowed(&me, &same_name_elsewhere).is_err_and(|why| why.contains("different certificate authority")));
        assert!(update_allowed(&me, &Signature::Unsigned).is_err());
        assert!(update_allowed(&me, &Signature::Invalid).is_err());
    }

    #[test]
    fn an_unsigned_copy_goes_by_the_checksum_but_never_runs_a_broken_signature() {
        let own = Signature::Unsigned;
        assert_eq!(update_allowed(&own, &Signature::Unsigned), Ok(()));
        assert_eq!(update_allowed(&own, &signed("CN=Beroris")), Ok(()), "the first signed release installs over an unsigned one");
        assert!(update_allowed(&own, &Signature::Invalid).is_err());
    }

    #[test]
    fn a_copy_whose_own_signature_cannot_be_checked_does_not_update_itself() {
        // Signed, but this computer can't say by whom: not the same as unsigned, or an unsigned
        // update would get in.
        let own = Signature::Invalid;
        for new in [Signature::Unsigned, signed("CN=Beroris"), Signature::Invalid] {
            assert!(update_allowed(&own, &new).is_err(), "{new:?}");
        }
    }

    #[test]
    fn a_file_with_no_signature_reads_as_unsigned() {
        // Not a program at all, and a program nobody signed: this test's own exe, unless the
        // build signed it.
        let text = std::env::temp_dir().join(format!("prism-signature-test-{}.txt", std::process::id()));
        std::fs::write(&text, b"plain text").unwrap();
        assert_eq!(of(&text), Signature::Unsigned);
        let _ = std::fs::remove_file(&text);
        // A file that can't be read isn't taken for unsigned: nothing vouches for it at all.
        assert_eq!(of(Path::new(r"C:\no\such\file.exe")), Signature::Invalid);
        if std::env::var_os("PRISM_TEST_SIGNED_FILE").is_none() {
            assert_eq!(of(&std::env::current_exe().unwrap()), Signature::Unsigned);
        }
    }

    #[test]
    fn a_program_that_carries_a_signature_is_never_read_as_unsigned() {
        let no_signature = TRUST_E_NOSIGNATURE.0;
        let reason = |e: windows::core::HRESULT| e.0 as u32;
        // Windows found nothing to check, and the file has nothing in it to check: not signed.
        assert_eq!(unverified(no_signature, reason(TRUST_E_NOSIGNATURE), || Some(false)), Signature::Unsigned);
        // Nor has a file that isn't a program at all.
        assert_eq!(unverified(TRUST_E_SUBJECT_FORM_UNKNOWN.0, 0, || Some(false)), Signature::Unsigned);
        // A file that couldn't be read might have had one: it isn't called unsigned.
        assert_eq!(unverified(no_signature, reason(TRUST_E_NOSIGNATURE), || None), Signature::Invalid);
        // Windows found nothing to check in a file that does carry a signature: its signature
        // checking isn't working here, in whichever way it says so. Signed, and not vouched for.
        assert_eq!(unverified(no_signature, reason(TRUST_E_NOSIGNATURE), || Some(true)), Signature::Invalid);
        assert_eq!(unverified(no_signature, reason(TRUST_E_PROVIDER_UNKNOWN), || Some(true)), Signature::Invalid);
        assert_eq!(unverified(TRUST_E_PROVIDER_UNKNOWN.0, 0, || Some(true)), Signature::Invalid);
        assert_eq!(unverified(TRUST_E_SUBJECT_FORM_UNKNOWN.0, 0, || Some(true)), Signature::Invalid);
        // "No signature" for some other reason is a file that couldn't be looked at.
        assert_eq!(unverified(no_signature, 5, || Some(false)), Signature::Invalid);
        // Anything else Windows says is a signature that doesn't hold, and the file isn't asked.
        let bad_digest = 0x8009_6010_u32 as i32;
        assert_eq!(unverified(bad_digest, 0, || panic!("not asked")), Signature::Invalid);
    }

    #[test]
    fn whether_a_program_carries_a_signature_is_read_from_the_file() {
        let carries = |path: &Path| carries_signature(&std::fs::File::open(path).unwrap());
        // Not programs, so nothing signed in them: plain text, something that only starts like
        // a program, and nothing at all.
        let dir = std::env::temp_dir();
        let text = dir.join(format!("prism-signature-test-{}-carries.txt", std::process::id()));
        for not_a_program in [&b"plain text"[..], b"MZ and then the rest of a program", b""] {
            std::fs::write(&text, not_a_program).unwrap();
            assert_eq!(carries(&text), Some(false));
        }
        // One that can't be read says nothing either way: here, opened only for writing.
        let unreadable = std::fs::OpenOptions::new().write(true).open(&text).unwrap();
        assert_eq!(carries_signature(&unreadable), None);
        drop(unreadable);
        let _ = std::fs::remove_file(&text);
        match std::env::var_os("PRISM_TEST_SIGNED_FILE") {
            // The build's signing test: a signed file carries one.
            Some(signed) => assert_eq!(carries(Path::new(&signed)), Some(true)),
            // Otherwise this test's own exe is a program nobody signed.
            None => assert_eq!(carries(&std::env::current_exe().unwrap()), Some(false)),
        }
    }

    /// The build's signing test: set `PRISM_TEST_SIGNED_FILE` to a file signed with a
    /// certificate this computer trusts and `PRISM_TEST_SIGNER` to part of its subject. Then a
    /// copy of it with one byte changed must stop verifying. Skipped when they aren't set.
    #[test]
    fn a_signed_file_names_its_signer_and_a_changed_one_does_not_verify() {
        let (Some(file), Some(signer)) = (std::env::var_os("PRISM_TEST_SIGNED_FILE"), std::env::var("PRISM_TEST_SIGNER").ok()) else { return };
        let file = Path::new(&file);
        let Signature::Signed { subject, authority } = of(file) else { panic!("{} isn't validly signed: {:?}", file.display(), of(file)) };
        assert!(subject.contains(&signer), "signed by {subject}, expected {signer}");
        assert!(authority.len() == 64 && authority.bytes().all(|b| b.is_ascii_hexdigit()), "which authority: {authority}");
        // A file is what it is whether it's asked about by name or while held open.
        assert_eq!(of_open(&std::fs::File::open(file).unwrap(), file), of(file));
        let mut bytes = std::fs::read(file).unwrap();
        // Well inside the code, away from the headers and the signature at the end.
        let middle = bytes.len() / 2;
        bytes[middle] ^= 0xFF;
        let changed = std::env::temp_dir().join(format!("prism-signature-test-{}.exe", std::process::id()));
        std::fs::write(&changed, bytes).unwrap();
        assert_eq!(of(&changed), Signature::Invalid);
        let _ = std::fs::remove_file(&changed);
    }
}
