//! Downloads over HTTPS with Windows' proxy settings, and the SHA-256 that checks them.
use crate::win::wide;
use std::fmt;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Networking::WinHttp::*;
use windows_sys::Win32::Security::Cryptography::*;

#[derive(Debug, PartialEq)]
pub enum Error {
    Unreachable(String),
    Status(String, u32),
    Interrupted(String),
    /// What receives the data didn't take it.
    Stopped(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Error::Unreachable(host) => write!(f, "couldn't reach {host}"),
            Error::Status(host, status) => write!(f, "{host} answered with HTTP {status}"),
            Error::Interrupted(host) => write!(f, "the download from {host} was interrupted"),
            Error::Stopped(why) => f.write_str(why),
        }
    }
}

/// What to ask for. A `body` makes it a POST; `from` asks for the rest from this byte on; `plain` allows http,
/// for what is checked another way.
#[derive(Default)]
pub struct Request<'a> { pub url: &'a str, pub agent: &'a str, pub headers: String, pub body: &'a [u8], pub from: u64, pub plain: bool }

struct Internet(*mut std::ffi::c_void);
impl Drop for Internet { fn drop(&mut self) { unsafe { WinHttpCloseHandle(self.0); } } }

/// Downloads an address, from https only to other https ones. Gives back the reply's first cookie.
pub fn download(ask: &Request, to: &mut dyn FnMut(&[u8]) -> Result<(), String>) -> Result<String, Error> {
    let https = ask.url.starts_with("https://");
    let (host, path) = ask.url.strip_prefix(if ask.plain && !https { "http://" } else { "https://" }).and_then(|u| u.split_at_checked(u.find('/')?)).ok_or_else(|| Error::Stopped(format!("Bad address: {}", ask.url)))?;
    let (name, port) = host.split_once(':').and_then(|(name, port)| Some((name, port.parse().ok()?))).unwrap_or((host, if https { INTERNET_DEFAULT_HTTPS_PORT } else { INTERNET_DEFAULT_HTTP_PORT }));
    let unreachable = || Error::Unreachable(format!("{host}: {}", std::io::Error::last_os_error()));
    let open = |handle: *mut std::ffi::c_void| if handle.is_null() { Err(unreachable()) } else { Ok(Internet(handle)) };
    unsafe {
        let session = open(WinHttpOpen(wide(ask.agent).as_ptr(), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, null(), null(), 0))?;
        WinHttpSetTimeouts(session.0, 10_000, 15_000, 30_000, 60_000);
        let server = open(WinHttpConnect(session.0, wide(name).as_ptr(), port, 0))?;
        let verb = if ask.body.is_empty() { "GET" } else { "POST" };
        let request = open(WinHttpOpenRequest(server.0, wide(verb).as_ptr(), wide(path).as_ptr(), null(), null(), null(), if https { WINHTTP_FLAG_SECURE } else { 0 }))?;
        let policy = WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP;
        WinHttpSetOption(request.0, WINHTTP_OPTION_REDIRECT_POLICY, (&raw const policy).cast(), 4);
        let mut headers = ask.headers.clone();
        if ask.from > 0 { headers += &format!("Range: bytes={}-\r\n", ask.from); }
        let headers = wide(headers);
        let body = ask.body.len() as u32;
        if WinHttpSendRequest(request.0, if headers.len() > 1 { headers.as_ptr() } else { null() }, headers.len() as u32 - 1, ask.body.as_ptr().cast(), body, body, 0) == 0
            || WinHttpReceiveResponse(request.0, null_mut()) == 0 { return Err(unreachable()); }
        let (mut status, mut size) = (0u32, 4);
        WinHttpQueryHeaders(request.0, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, null(), (&raw mut status).cast(), &mut size, null_mut());
        if status != if ask.from > 0 { 206 } else { 200 } { return Err(Error::Status(host.into(), status)); }
        let mut cookie = [0u16; 2048];
        let mut size = size_of_val(&cookie) as u32 - 2;
        if WinHttpQueryHeaders(request.0, WINHTTP_QUERY_SET_COOKIE, null(), cookie.as_mut_ptr().cast(), &mut size, null_mut()) == 0 { cookie[0] = 0; }
        let mut buffer = vec![0u8; 1 << 16];
        loop {
            let mut got = 0;
            if WinHttpReadData(request.0, buffer.as_mut_ptr().cast(), buffer.len() as u32, &mut got) == 0 { return Err(Error::Interrupted(host.into())); }
            if got == 0 { return Ok(crate::win::from_wide(&cookie).split(';').next().unwrap_or_default().into()); }
            to(&buffer[..got as usize]).map_err(Error::Stopped)?;
        }
    }
}

/// A small reply, whole.
pub fn get(ask: &Request, max_bytes: usize) -> Result<Vec<u8>, Error> {
    let mut all = Vec::new();
    download(ask, &mut |part| {
        if all.len() + part.len() > max_bytes { return Err(format!("{} is larger than expected", ask.url)); }
        all.extend_from_slice(part);
        Ok(())
    })?;
    Ok(all)
}

pub struct Sha256(BCRYPT_HASH_HANDLE);

impl Default for Sha256 {
    fn default() -> Sha256 {
        let mut hash = null_mut();
        assert_eq!(unsafe { BCryptCreateHash(BCRYPT_SHA256_ALG_HANDLE, &mut hash, null_mut(), 0, null(), 0, 0) }, 0, "Windows has no SHA-256");
        Sha256(hash)
    }
}

impl Sha256 {
    pub fn update(&mut self, bytes: &[u8]) { for part in bytes.chunks(1 << 30) { unsafe { BCryptHashData(self.0, part.as_ptr(), part.len() as u32, 0); } } }

    pub fn finish(self) -> [u8; 32] {
        let mut digest = [0; 32];
        unsafe { BCryptFinishHash(self.0, digest.as_mut_ptr(), 32, 0); }
        digest
    }
}
impl Drop for Sha256 { fn drop(&mut self) { unsafe { BCryptDestroyHash(self.0); } } }

pub fn sha256(bytes: &[u8]) -> [u8; 32] {
    let mut hash = Sha256::default();
    hash.update(bytes);
    hash.finish()
}

/// Whether `signature` (2048 bits, first byte first) is this RSA key's of a SHA-256. The exponent is 65537.
pub fn signed_by(modulus: &[u8], sum: &[u8; 32], signature: &[u8]) -> bool {
    let mut blob = Vec::new();
    for n in [BCRYPT_RSAPUBLIC_MAGIC, modulus.len() as u32 * 8, 3, modulus.len() as u32, 0, 0] { blob.extend(n.to_le_bytes()); }
    blob.extend([1, 0, 1]);
    blob.extend(modulus);
    unsafe {
        let mut key = null_mut();
        if BCryptImportKeyPair(BCRYPT_RSA_ALG_HANDLE, null_mut(), BCRYPT_RSAPUBLIC_BLOB, &mut key, blob.as_ptr(), blob.len() as u32, 0) != 0 { return false; }
        let padding = BCRYPT_PKCS1_PADDING_INFO { pszAlgId: BCRYPT_SHA256_ALGORITHM };
        let right = BCryptVerifySignature(key, (&raw const padding).cast(), sum.as_ptr(), 32, signature.as_ptr(), signature.len() as u32, BCRYPT_PAD_PKCS1) == 0;
        BCryptDestroyKey(key);
        right
    }
}

pub fn hex(bytes: &[u8]) -> String { bytes.iter().map(|b| format!("{b:02x}")).collect() }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes() {
        assert_eq!(hex(&sha256(b"abc")), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }

    #[test]
    fn refuses_plain_http() {
        assert!(matches!(get(&Request { url: "http://example.com/", ..Default::default() }, 1), Err(Error::Stopped(_))));
    }
}
