//! i北航 (WeCom private deployment) native login and CAS bridge, ported from UBAA.
//!
//! Speaks the i北航 Windows client protocol against qywx.buaa.edu.cn to obtain an `mc-wx` OAuth code,
//! which CAS accepts without the password form (and therefore without its captcha). Failures are
//! non-fatal: callers fall back to the plain SSO login.

use std::io::{Read, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use aes::Aes128;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use cipher::{BlockModeDecrypt, BlockModeEncrypt, KeyIvInit, block_padding::Pkcs7};
use flate2::{Compression, read::ZlibDecoder, write::ZlibEncoder};
use rand::RngExt as _;
use rsa::pkcs1::DecodeRsaPublicKey as _;
use rsa::pkcs8::DecodePublicKey as _;
use rsa::traits::PublicKeyParts as _;
use rsa::{Pkcs1v15Encrypt, PublicKey};
use serde_json::{Value, json};
use url::Url;
use uuid::Uuid;

use super::webvpn::{from_webvpn_url, route_url};
use super::{BuaaError, Http, Net, Resp, Result, clear_state, http, load_state, save_state, state_str};
use crate::App;

const ORIGIN: &str = "https://qywx.buaa.edu.cn";
const VERSION: &str = "3.5.0.4370";
const CONFIG_URL: &str = "https://qywx.buaa.edu.cn/wework_admin/client_corp_conf?version=2&platform=windows&app_version=3.5.0.4370&agency=beihang&is_pad=0";
const SSO_LOGIN_URL: &str = "https://sso.buaa.edu.cn/login";
const CLIENT_REDIRECT_URL: &str =
    "https://sso.buaa.edu.cn/clientredirect?client_name=mc-wx&javax.faces.partial.ajax=true";
const BRIDGE_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36 (MicroMessenger/6.2) wxwork/3.5.0.4370 wxworklocal/3.5.0.4370 wwlocal/3.5.0.4370 WXWorklocalClientType/Windows WXWorkLocal/3.5.0.4370";
const SSO_HOST: &str = "sso.buaa.edu.cn";
const APP_HOST: &str = "app.buaa.edu.cn";
const OAUTH_HOST: &str = "open.weixin.qq.com";
const UC_HOST: &str = "uc.buaa.edu.cn";
const TICKET_KEY: &str = "ibuaa";
const MAX_BYTES: usize = 1024 * 1024;
const MAX_FIELDS: usize = 256;
const MAX_BRIDGE_REDIRECTS: usize = 16;
const PLAIN: u8 = 0x1f;
const ENCRYPTED: u8 = 0x2f;

type NResult<T> = std::result::Result<T, NativeError>;

#[derive(Debug)]
enum NativeError {
    Invalid(&'static str),
    Rejected(i32),
    Transport(BuaaError),
}

impl std::fmt::Display for NativeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(what) => write!(f, "i北航原生响应无效 ({what})"),
            Self::Rejected(code) => write!(f, "i北航原生服务返回状态 {code}"),
            Self::Transport(e) => write!(f, "i北航原生请求失败: {e}"),
        }
    }
}

fn invalid<T>(what: &'static str) -> NResult<T> {
    Err(NativeError::Invalid(what))
}

// In-memory native session cache (per process; the TGT itself is persisted in the kv store).

#[derive(Default)]
pub struct Cache(Mutex<Option<(String, Arc<Session>)>>);

impl Cache {
    fn get(&self, account: &str) -> Option<Arc<Session>> {
        let guard = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.as_ref().filter(|(owner, _)| owner == account).map(|(_, session)| session.clone())
    }

    fn set(&self, account: &str, session: Arc<Session>) {
        let mut guard = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = Some((account.to_owned(), session));
    }

    fn clear_if(&self, account: &str) {
        let mut guard = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.as_ref().is_some_and(|(owner, _)| owner == account) {
            *guard = None;
        }
    }

    pub fn clear(&self) {
        *self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }
}

#[derive(Clone, Copy)]
struct Device {
    user_id: u64,
    corp_id: u64,
    id: Uuid,
}

#[derive(Clone)]
struct Ticket {
    device: Device,
    tgt: Vec<u8>,
    key: [u8; 16],
}

struct Session {
    ticket: Arc<Ticket>,
    session_key: [u8; 16],
    hkey: [u8; 16],
    session_ticket: Vec<u8>,
    sequence: AtomicU64,
}

impl Ticket {
    fn new(device: Device, tgt: &[u8], tgt_key: &[u8]) -> NResult<Self> {
        if tgt.is_empty() || device.user_id == 0 || device.corp_id == 0 || device.id.is_nil() {
            return invalid("ticket");
        }
        let key: [u8; 16] = tgt_key.try_into().map_err(|_| NativeError::Invalid("ticket"))?;
        Ok(Self { device, tgt: tgt.to_vec(), key })
    }
}

// Protobuf wire helpers.

fn varint(mut value: u64, out: &mut Vec<u8>) {
    while value >= 128 {
        out.push(value.to_le_bytes()[0] | 0x80);
        value >>= 7;
    }
    out.push(value.to_le_bytes()[0]);
}

fn read_varint(data: &mut &[u8]) -> NResult<u64> {
    let mut result = 0;
    for shift in (0..64).step_by(7) {
        let (&byte, rest) = data.split_first().ok_or(NativeError::Invalid("varint"))?;
        *data = rest;
        if shift == 63 && byte > 1 {
            return invalid("varint");
        }
        result |= u64::from(byte & 0x7f) << shift;
        if byte < 128 {
            return Ok(result);
        }
    }
    invalid("varint")
}

fn uint(field: u32, value: u64) -> Vec<u8> {
    let mut bytes = Vec::new();
    varint(u64::from(field) << 3, &mut bytes);
    varint(value, &mut bytes);
    bytes
}

fn blob(field: u32, value: impl AsRef<[u8]>) -> Vec<u8> {
    let mut bytes = Vec::new();
    append_blob(&mut bytes, field, value.as_ref());
    bytes
}

fn append_blob(bytes: &mut Vec<u8>, field: u32, value: &[u8]) {
    varint((u64::from(field) << 3) | 2, bytes);
    varint(value.len() as u64, bytes);
    bytes.extend_from_slice(value);
}

enum Field<'a> {
    Uint(u64),
    Blob(&'a [u8]),
    Fixed,
}

fn read_field<'a>(data: &mut &'a [u8]) -> NResult<(u32, Field<'a>)> {
    let tag = read_varint(data)?;
    let number = u32::try_from(tag >> 3).map_err(|_| NativeError::Invalid("field"))?;
    if !(1..=(1 << 29) - 1).contains(&number) {
        return invalid("field");
    }
    let size = match tag & 7 {
        0 => return Ok((number, Field::Uint(read_varint(data)?))),
        1 => 8,
        2 => usize::try_from(read_varint(data)?).map_err(|_| NativeError::Invalid("field"))?,
        5 => 4,
        _ => return invalid("field"),
    };
    let (value, rest) = data.split_at_checked(size).ok_or(NativeError::Invalid("field"))?;
    *data = rest;
    Ok((number, if tag & 7 == 2 { Field::Blob(value) } else { Field::Fixed }))
}

struct Message<'a>(std::collections::BTreeMap<u32, Field<'a>>);

fn message(data: &[u8]) -> NResult<Message<'_>> {
    if data.len() > MAX_BYTES {
        return invalid("message");
    }
    let mut data = data;
    let mut fields = std::collections::BTreeMap::new();
    while !data.is_empty() {
        if fields.len() >= MAX_FIELDS {
            return invalid("message");
        }
        let (number, field) = read_field(&mut data)?;
        fields.insert(number, field);
    }
    Ok(Message(fields))
}

impl<'a> Message<'a> {
    fn uint(&self, field: u32) -> NResult<Option<u64>> {
        match self.0.get(&field) {
            Some(Field::Uint(value)) => Ok(Some(*value)),
            None => Ok(None),
            _ => invalid("field type"),
        }
    }

    fn blob(&self, field: u32) -> NResult<Option<&'a [u8]>> {
        match self.0.get(&field) {
            Some(Field::Blob(value)) => Ok(Some(value)),
            None => Ok(None),
            _ => invalid("field type"),
        }
    }

    fn required_uint(&self, field: u32) -> NResult<u64> {
        self.uint(field)?.ok_or(NativeError::Invalid("missing uint"))
    }

    fn required_blob(&self, field: u32) -> NResult<&'a [u8]> {
        self.blob(field)?.ok_or(NativeError::Invalid("missing blob"))
    }
}

struct Frame<'a> {
    marker: u8,
    header: &'a [u8],
    body: &'a [u8],
}

impl<'a> Frame<'a> {
    fn decode(data: &'a [u8]) -> NResult<Self> {
        if !(6..=MAX_BYTES).contains(&data.len())
            || !matches!(data[0], PLAIN | ENCRYPTED)
            || data.last() != data.first()
        {
            return invalid("frame");
        }
        let size = u32::from_be_bytes([data[1], data[2], data[3], data[4]]) as usize;
        let (header, body) = data[5..data.len() - 1].split_at_checked(size).ok_or(NativeError::Invalid("frame"))?;
        Ok(Self { marker: data[0], header, body })
    }

    fn encode(&self) -> Vec<u8> {
        let size = u32::try_from(self.header.len()).expect("header length bounded");
        let mut data = Vec::with_capacity(6 + self.header.len() + self.body.len());
        data.push(self.marker);
        data.extend(size.to_be_bytes());
        data.extend_from_slice(self.header);
        data.extend_from_slice(self.body);
        data.push(self.marker);
        data
    }
}

// Crypto helpers.

fn fnv1a(data: &[u8]) -> u32 {
    data.iter().fold(2_166_136_261, |hash, byte| (hash ^ u32::from(*byte)).wrapping_mul(16_777_619))
}

fn public_key(der: &[u8]) -> NResult<PublicKey> {
    let key = PublicKey::from_public_key_der(der)
        .or_else(|_| PublicKey::from_pkcs1_der(der))
        .map_err(|_| NativeError::Invalid("public key"))?;
    if key.n().bit_width() != 2048 {
        return invalid("public key");
    }
    Ok(key)
}

fn rsa_encrypt_chunked(key: &PublicKey, payload: &[u8]) -> NResult<Vec<u8>> {
    let mut rng = rand::rng();
    let mut output = Vec::new();
    for chunk in payload.chunks(key.size() - 11) {
        output.extend(key.encrypt(&mut rng, Pkcs1v15Encrypt, chunk).map_err(|_| NativeError::Invalid("rsa"))?);
    }
    Ok(output)
}

fn random_key() -> [u8; 16] {
    let mut key = [0u8; 16];
    let mut rng = rand::rng();
    for byte in key.iter_mut() {
        *byte = rng.random_range(1..=255);
    }
    key
}

fn aes_encrypt(key: &[u8; 16], payload: &[u8]) -> NResult<Vec<u8>> {
    aes_encrypt_with(key, payload, rand::random(), rand::rng().random_range(0..32768))
}

fn aes_encrypt_with(key: &[u8; 16], payload: &[u8], iv: [u8; 16], nonce: u32) -> NResult<Vec<u8>> {
    let mut plain = Vec::with_capacity(payload.len() + 24);
    plain.extend_from_slice(payload);
    plain.extend(nonce.to_le_bytes());
    let checksum = fnv1a(&plain).to_be_bytes();
    plain.extend(checksum);
    let size = plain.len();
    plain.resize(size + 16, 0);
    let encrypted = cbc::Encryptor::<Aes128>::new(key.into(), (&iv).into())
        .encrypt_padded::<Pkcs7>(&mut plain, size)
        .map_err(|_| NativeError::Invalid("aes"))?;
    let mut output = iv.to_vec();
    output.extend_from_slice(encrypted);
    Ok(output)
}

fn aes_decrypt(key: &[u8; 16], envelope: &[u8]) -> NResult<Vec<u8>> {
    if envelope.len() < 32 || !envelope.len().is_multiple_of(16) {
        return invalid("aes");
    }
    let (iv, ciphertext) = envelope.split_at(16);
    let mut buffer = ciphertext.to_vec();
    let clear = cbc::Decryptor::<Aes128>::new_from_slices(key, iv)
        .map_err(|_| NativeError::Invalid("aes"))?
        .decrypt_padded::<Pkcs7>(&mut buffer)
        .map_err(|_| NativeError::Invalid("aes"))?;
    let size = clear.len().checked_sub(8).ok_or(NativeError::Invalid("aes"))?;
    let (checked, hash) = clear.split_at(size + 4);
    if fnv1a(checked).to_be_bytes() != hash {
        return invalid("aes");
    }
    Ok(clear[..size].to_vec())
}

fn zlib_compress(bytes: &[u8]) -> NResult<Vec<u8>> {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(bytes).map_err(|_| NativeError::Invalid("zlib"))?;
    encoder.finish().map_err(|_| NativeError::Invalid("zlib"))
}

fn zlib_decompress_bounded(bytes: &[u8]) -> NResult<Vec<u8>> {
    let mut result = Vec::new();
    ZlibDecoder::new(bytes)
        .take(MAX_BYTES as u64 + 1)
        .read_to_end(&mut result)
        .map_err(|_| NativeError::Invalid("zlib"))?;
    if result.len() > MAX_BYTES {
        return invalid("zlib");
    }
    Ok(result)
}

// Device identification and request headers.

impl Device {
    fn cli_info(&self) -> Vec<u8> {
        [
            blob(1, "6"),
            uint(2, self.user_id),
            blob(3, ""),
            blob(4, self.id.to_string()),
            uint(5, 65537),
            blob(6, VERSION),
            blob(7, "UBAA"),
            blob(1008, "Windows-10-10.0.19045-SP0"),
            blob(1011, "8388608"),
            blob(1012, "0"),
        ]
        .concat()
    }

    fn header(&self, command: u64, sequence: u64, length: usize, session_ticket: &[u8]) -> Vec<u8> {
        [
            uint(1, 1),
            uint(2, 6),
            uint(3, self.user_id),
            uint(4, 65537),
            uint(5, command),
            uint(6, sequence),
            uint(7, length as u64),
            blob(8, self.id.to_string()),
            blob(9, VERSION),
            uint(10, self.corp_id),
            blob(11, session_ticket),
            uint(15, 0),
            blob(1001, "WXWorkLocal"),
            blob(1002, "x64"),
            blob(1004, b""),
        ]
        .concat()
    }
}

// Native protocol.

struct Config {
    corp_id: u64,
    public_key: PublicKey,
}

fn unix_seconds() -> u64 {
    crate::util::now().timestamp().max(0) as u64
}

fn parse_config(body: &[u8]) -> NResult<Config> {
    let config: Value = serde_json::from_slice(body).map_err(|_| NativeError::Invalid("config"))?;
    let corp_id = config["corp_id"]
        .as_u64()
        .or_else(|| config["corp_id"].as_str()?.parse().ok())
        .filter(|id| *id != 0)
        .ok_or(NativeError::Invalid("config"))?;
    let certificate = config["login_type"]["certificateinfo"].as_str().ok_or(NativeError::Invalid("config"))?;
    Ok(Config { corp_id, public_key: public_key(&certificate_der(certificate)?)? })
}

fn certificate_der(certificate: &str) -> NResult<Vec<u8>> {
    let certificate: Value = serde_json::from_str(certificate).map_err(|_| NativeError::Invalid("cert"))?;
    let encoded = certificate["content"]
        .as_str()
        .ok_or(NativeError::Invalid("cert"))?
        .split('&')
        .filter_map(|part| part.split_once('='))
        .find_map(|(name, value)| (name == "corprsa").then_some(value))
        .ok_or(NativeError::Invalid("cert"))?;
    STANDARD.decode(encoded).map_err(|_| NativeError::Invalid("cert"))
}

fn check_result(fields: &Message<'_>, field: u32) -> NResult<()> {
    let raw = fields.uint(field)?.unwrap_or_default().to_le_bytes();
    let code = i32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
    if code == 0 { Ok(()) } else { Err(NativeError::Rejected(code)) }
}

fn check_st(fields: &Message<'_>) -> NResult<()> {
    if fields.blob(1003)?.is_some_and(|key| !key.is_empty()) {
        return invalid("integrity");
    }
    Ok(())
}

fn check_challenge(fields: &Message<'_>, challenge: u64) -> NResult<()> {
    if fields.required_uint(1)? != challenge + 1 {
        return invalid("challenge");
    }
    Ok(())
}

fn native_client() -> Http {
    Http::new(Arc::default(), false, 25)
}

async fn native_send(
    native: &Http,
    path: &str,
    name: &str,
    user_id: u64,
    head_hex: &[u8],
    frame: &[u8],
) -> NResult<Resp> {
    let url = format!("{ORIGIN}{path}?inputf=pb&outputf=pb");
    let mut req = native
        .client
        .post(&url)
        .header("Content-Type", "application/x-protobuf")
        .header("cgi_name", name)
        .header("HeadHex", STANDARD.encode(head_hex))
        .body(frame.to_vec());
    if user_id != 0 {
        req = req.header("uin", user_id.to_string());
    }
    let resp = native.send(req).await.map_err(NativeError::Transport)?;
    if resp.url != url || resp.status != 200 {
        return invalid("http");
    }
    Ok(resp)
}

async fn load_config(native: &Http) -> NResult<Config> {
    let resp = native.get(CONFIG_URL).await.map_err(NativeError::Transport)?;
    if resp.status != 200 || resp.url != CONFIG_URL {
        return invalid("config http");
    }
    parse_config(&resp.body)
}

async fn unkey(native: &Http, device: &Device, command: u64, name: &str, body: &[u8]) -> NResult<Vec<u8>> {
    let header = device.header(command, 1, body.len(), b"");
    let frame = Frame { marker: PLAIN, header: &header, body };
    let response = native_send(native, "/cgi-bin/unkey", name, device.user_id, &header, &frame.encode()).await?;
    let frame = Frame::decode(&response.body)?;
    if frame.marker != PLAIN || message(frame.header)?.required_uint(5)? != command {
        return invalid("unkey");
    }
    let reply = message(frame.body)?;
    check_result(&message(reply.required_blob(1)?)?, 1)?;
    Ok(message(reply.required_blob(2)?)?.required_blob(1)?.to_vec())
}

async fn login_with_password(native: &Http, config: &Config, username: &str, password: &str) -> NResult<Session> {
    let mut device = Device { user_id: 0, corp_id: config.corp_id, id: Uuid::new_v4() };
    let response_key = random_key();
    let mut plain = uint(1, device.corp_id);
    append_blob(&mut plain, 2, username.as_bytes());
    append_blob(&mut plain, 3, password.as_bytes());
    append_blob(&mut plain, 4, &response_key);
    plain.extend(blob(6, device.cli_info()));
    plain.extend(uint(7, unix_seconds()));
    let body = blob(1, rsa_encrypt_chunked(&config.public_key, &plain)?);
    let encrypted = unkey(native, &device, 5006, "ad_domain_login_task", &body).await?;
    let clear = aes_decrypt(&response_key, &encrypted)?;
    let login = message(message(&clear)?.required_blob(1)?)?;
    device.user_id = login.required_uint(1)?;
    let ticket = Ticket::new(device, login.required_blob(2)?, login.required_blob(3)?)?;
    exchange(native, config, Arc::new(ticket)).await
}

async fn exchange(native: &Http, config: &Config, ticket: Arc<Ticket>) -> NResult<Session> {
    if config.corp_id != ticket.device.corp_id {
        return invalid("corp");
    }
    let st_bytes = get_st(native, &ticket).await?;
    let st = message(&st_bytes)?;
    check_st(&st)?;
    let session_key: [u8; 16] = st.required_blob(1)?.try_into().map_err(|_| NativeError::Invalid("st"))?;
    let session_ticket = st.blob(3)?.unwrap_or_default().to_vec();
    let hkey = get_hkey(native, &ticket.device, &session_key, st.required_blob(2)?).await?;
    let session = Session { ticket, session_key, hkey, session_ticket, sequence: AtomicU64::new(1) };
    initialize_session(native, &session).await?;
    Ok(session)
}

async fn get_st(native: &Http, ticket: &Ticket) -> NResult<Vec<u8>> {
    let device = &ticket.device;
    let plain = [blob(1, device.cli_info()), blob(2, blob(1, "wework")), uint(3, unix_seconds())].concat();
    let mut body = uint(1, device.user_id);
    body.extend(blob(2, aes_encrypt(&ticket.key, &plain)?));
    append_blob(&mut body, 3, &ticket.tgt);
    for (field, value) in [(6, 1), (7, 1), (8, 1), (5, 0)] {
        body.extend(uint(field, value));
    }
    let reply = unkey(native, device, 3004, "get_st", &body).await?;
    aes_decrypt(&ticket.key, &reply)
}

async fn get_hkey(native: &Http, device: &Device, session_key: &[u8; 16], st: &[u8]) -> NResult<[u8; 16]> {
    if st.is_empty() {
        return invalid("st");
    }
    let challenge: u64 = rand::rng().random_range(0..32768);
    let id = device.id.to_string();
    let plain = [blob(1, device.cli_info()), uint(2, challenge), blob(4, &id)].concat();
    let mut body = uint(1, device.user_id);
    body.extend(blob(2, aes_encrypt(session_key, &plain)?));
    append_blob(&mut body, 3, st);
    body.extend([uint(6, 1), blob(9, &id), uint(10, 0), uint(1000, 0)].concat());
    let reply = unkey(native, device, 10, "get_hkey", &body).await?;
    let clear = aes_decrypt(session_key, &reply)?;
    let fields = message(&clear)?;
    check_challenge(&fields, challenge)?;
    fields.required_blob(3)?.try_into().map_err(|_| NativeError::Invalid("hkey"))
}

async fn initialize_session(native: &Http, session: &Session) -> NResult<()> {
    let body = [blob(1, session.ticket.device.cli_info()), uint(2, 0), uint(3, 1)].concat();
    let reply = business(native, session, 2251, "/cgi-bin/key", "check_login_status", &body).await?;
    check_result(&message(message(&reply)?.required_blob(1)?)?, 1)
}

async fn authorize(native: &Http, session: &Session, authorization: &Url) -> NResult<Url> {
    let body = [
        blob(1, authorization.as_str()),
        blob(2, Uuid::new_v4().to_string()),
        uint(3, session.ticket.device.user_id),
        uint(6, 0),
        uint(7, 0),
        uint(8, 0),
    ]
    .concat();
    let reply = business(native, session, 131, "/cgi-bin/", "check_oauth2", &body).await?;
    let reply = message(&reply)?;
    check_result(&message(reply.required_blob(1)?)?, 1)?;
    let authorization = message(reply.required_blob(2)?)?;
    let callback = std::str::from_utf8(authorization.required_blob(1)?).map_err(|_| NativeError::Invalid("oauth"))?;
    let callback = Url::parse(callback).map_err(|_| NativeError::Invalid("oauth"))?;
    if authorization.required_uint(2)? != 1
        || !callback.query_pairs().any(|(name, value)| name == "code" && !value.is_empty())
    {
        return invalid("oauth");
    }
    Ok(callback)
}

async fn business(
    native: &Http,
    session: &Session,
    command: u64,
    path: &str,
    name: &str,
    body: &[u8],
) -> NResult<Vec<u8>> {
    let compressed = body.len() > 100;
    let compressed_body;
    let body = if compressed {
        compressed_body = zlib_compress(body)?;
        compressed_body.as_slice()
    } else {
        body
    };
    let encrypted_body = aes_encrypt(&session.session_key, body)?;
    let device = &session.ticket.device;
    let sequence = session.sequence.fetch_add(1, Ordering::Relaxed) + 1;
    let mut header = device.header(command, sequence, encrypted_body.len(), &session.session_ticket);
    header.extend(uint(12, 1));
    header.extend(uint(13, u64::from(compressed)));
    header.extend(blob(1003, rand::random::<[u8; 16]>()));
    let encrypted_header = aes_encrypt(&session.hkey, &header)?;
    let frame = Frame { marker: ENCRYPTED, header: &encrypted_header, body: &encrypted_body };
    let head_hex = aes_encrypt(&session.hkey, &header)?;
    let response = native_send(native, path, name, device.user_id, &head_hex, &frame.encode()).await?;
    let frame = Frame::decode(&response.body)?;
    let header =
        if frame.marker == ENCRYPTED { aes_decrypt(&session.hkey, frame.header)? } else { frame.header.to_vec() };
    let header = message(&header)?;
    if header.required_uint(5)? != command {
        return invalid("business");
    }
    check_result(&header, 7)?;
    let body =
        if frame.marker == ENCRYPTED { aes_decrypt(&session.session_key, frame.body)? } else { frame.body.to_vec() };
    if header.uint(10)?.unwrap_or_default() != 0 { zlib_decompress_bounded(&body) } else { Ok(body) }
}

// Ticket persistence (encrypted in the kv store, tied to the student id).

fn save_ticket(app: &App, account: &str, ticket: &Ticket) -> Result<()> {
    save_state(
        app,
        TICKET_KEY,
        &json!({
            "account": account,
            "user_id": ticket.device.user_id,
            "corp_id": ticket.device.corp_id,
            "device_id": ticket.device.id.to_string(),
            "tgt": STANDARD.encode(&ticket.tgt),
            "key": STANDARD.encode(ticket.key),
        }),
    )
}

fn load_ticket(app: &App, account: &str) -> Option<Ticket> {
    let state = load_state(app, TICKET_KEY);
    if !state.is_object() || !state_str(&state, "account").eq_ignore_ascii_case(account) {
        return None;
    }
    let device = Device {
        user_id: state.get("user_id").and_then(Value::as_u64)?,
        corp_id: state.get("corp_id").and_then(Value::as_u64)?,
        id: Uuid::parse_str(&state_str(&state, "device_id")).ok()?,
    };
    let tgt = STANDARD.decode(state_str(&state, "tgt")).ok()?;
    let key = STANDARD.decode(state_str(&state, "key")).ok()?;
    Ticket::new(device, &tgt, &key).ok()
}

/// Drop the stored native ticket after the plain SSO login rejected the account's credentials.
pub fn discard(app: &App, account: &str) {
    let account = account.trim().to_ascii_uppercase();
    app.ibuaa.clear_if(&account);
    let state = load_state(app, TICKET_KEY);
    if state.is_object() && state_str(&state, "account").eq_ignore_ascii_case(&account) {
        let _ = clear_state(app, TICKET_KEY);
    }
}

// CAS bridge.

#[derive(Debug)]
enum BridgeError {
    AuthorizeRejected(i32),
    Failed(String),
}

impl std::fmt::Display for BridgeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::AuthorizeRejected(code) => write!(f, "i北航 OAuth 授权被拒 ({code})"),
            Self::Failed(message) => f.write_str(message),
        }
    }
}

fn failed<T>(message: &str) -> std::result::Result<T, BridgeError> {
    Err(BridgeError::Failed(message.to_owned()))
}

fn is_redirect(status: u16) -> bool {
    matches!(status, 301 | 302 | 303 | 307 | 308)
}

fn is_https_host(url: &Url, host: &str) -> bool {
    url.scheme() == "https"
        && url.host_str() == Some(host)
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
}

fn is_webvpn_protocol(segment: &str) -> bool {
    matches!(segment, "http" | "https" | "ws" | "wss")
        || ["http-", "https-", "ws-", "wss-"].iter().any(|prefix| segment.starts_with(prefix))
}

fn explicit_wrapper(location: &str) -> bool {
    let first = location.trim_start_matches('/').split('/').next().unwrap_or_default();
    location.starts_with('/') && is_webvpn_protocol(first)
}

fn redirect_target(current: &str, location: &str) -> std::result::Result<Url, BridgeError> {
    if Url::parse(location).is_err() && !location.starts_with("//") && !explicit_wrapper(location) {
        let base = Url::parse(&from_webvpn_url(current)).map_err(|_| BridgeError::Failed("跳转基址无效".into()))?;
        return if location.is_empty() {
            Ok(base)
        } else {
            base.join(location).map_err(|_| BridgeError::Failed("跳转目标无效".into()))
        };
    }
    let joined = Url::parse(current)
        .and_then(|base| base.join(location))
        .map_err(|_| BridgeError::Failed("跳转目标无效".into()))?;
    Url::parse(&from_webvpn_url(joined.as_str())).map_err(|_| BridgeError::Failed("跳转目标无效".into()))
}

async fn bridge_get(
    http: &Http,
    net: Net,
    direct: &str,
    xhr: bool,
    referer: Option<&str>,
) -> std::result::Result<Resp, BridgeError> {
    let target = Url::parse(direct).map_err(|_| BridgeError::Failed("i北航桥接跳转无效".into()))?;
    if !is_https_host(&target, SSO_HOST) && !is_https_host(&target, APP_HOST) {
        return failed("i北航桥接跳转无效");
    }
    let routed = route_url(direct, net);
    let mut req = http.client.get(&routed).header(reqwest::header::USER_AGENT, BRIDGE_UA);
    if xhr {
        req = req.header("X-Requested-With", "XMLHttpRequest");
    }
    if let Some(referer) = referer {
        req = req.header(reqwest::header::REFERER, referer);
    }
    let resp = http.send(req).await.map_err(|e| BridgeError::Failed(format!("i北航桥接请求失败: {e}")))?;
    if resp.url != routed {
        return failed("i北航桥接跳转无效");
    }
    Ok(resp)
}

fn xml_redirect(resp: &Resp) -> std::result::Result<String, BridgeError> {
    if resp.status != 200 {
        return failed("i北航桥接响应无效");
    }
    let xml = resp.text();
    let fragment = scraper::Html::parse_fragment(&xml);
    let selector = scraper::Selector::parse("redirect").expect("static selector");
    let mut matches = fragment.select(&selector);
    let value = matches
        .next()
        .and_then(|el| el.value().attr("url"))
        .filter(|url| !url.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| BridgeError::Failed("i北航桥接跳转无效".into()))?;
    if matches.next().is_some() {
        return failed("i北航桥接跳转无效");
    }
    Ok(value)
}

async fn bridge(
    app: &App,
    native: &Http,
    http: &Http,
    net: Net,
    session: &Session,
) -> std::result::Result<Option<String>, BridgeError> {
    let login = bridge_get(http, net, SSO_LOGIN_URL, false, None).await?;
    if login.status != 200 {
        return failed("i北航桥接登录页无效");
    }
    let redirect = bridge_get(http, net, CLIENT_REDIRECT_URL, true, Some(&login.url)).await?;
    let xml_url = xml_redirect(&redirect)?;
    let mut current = redirect_target(&redirect.url, &xml_url)?;
    if !is_https_host(&current, APP_HOST) {
        return failed("i北航桥接跳转无效");
    }
    let mut authorized = false;
    for _ in 0..MAX_BRIDGE_REDIRECTS {
        if is_https_host(&current, OAUTH_HOST) && current.path() == "/connect/oauth2/authorize" && !authorized {
            let callback = match authorize(native, session, &current).await {
                Ok(callback) => callback,
                Err(NativeError::Rejected(code)) => return Err(BridgeError::AuthorizeRejected(code)),
                Err(e) => return failed(&format!("i北航 OAuth 授权失败: {e}")),
            };
            if !is_https_host(&callback, APP_HOST) {
                return failed("i北航 OAuth 回调地址无效");
            }
            current = callback;
            authorized = true;
        }
        let resp = bridge_get(http, net, current.as_str(), false, None).await?;
        if is_redirect(resp.status) {
            let location = resp
                .location
                .as_deref()
                .filter(|l| !l.is_empty())
                .ok_or_else(|| BridgeError::Failed("i北航桥接缺少跳转地址".into()))?;
            let target = redirect_target(&resp.url, location)?;
            if target.host_str() == Some(UC_HOST) {
                if authorized && current.host_str() == Some(SSO_HOST) && current.path() == "/login" {
                    return super::sso::finish_login(app, http, net)
                        .await
                        .map_err(|e| BridgeError::Failed(format!("i北航桥接验证失败: {e}")));
                }
                return failed("i北航桥接跳转无效");
            }
            current = target;
        } else if resp.status == 200
            && authorized
            && current.host_str() == Some(SSO_HOST)
            && current.path() == "/cas/redirect.html"
        {
            let prepared = bridge_get(http, net, SSO_LOGIN_URL, true, None).await?;
            if prepared.status != 200 && !is_redirect(prepared.status) {
                return failed("i北航桥接跳转无效");
            }
            current.set_path("/login");
        } else {
            return failed("i北航桥接跳转无效");
        }
    }
    failed("i北航桥接重定向次数超过上限")
}

async fn establish(
    app: &App,
    native: &Http,
    config: &Config,
    account: &str,
    username: &str,
    password: &str,
    fresh: bool,
) -> NResult<Arc<Session>> {
    if !fresh && let Some(session) = app.ibuaa.get(account) {
        tracing::debug!("复用 i北航原生会话");
        return Ok(session);
    }
    let ticket = if fresh { None } else { load_ticket(app, account) };
    let session = match ticket {
        Some(ticket) if config.corp_id == ticket.device.corp_id => {
            match exchange(native, config, Arc::new(ticket)).await {
                Ok(session) => {
                    tracing::debug!("i北航 TGT 续期成功");
                    session
                }
                Err(e) => {
                    tracing::debug!("i北航 TGT 续期失败，改用密码登录: {e}");
                    login_with_password(native, config, username, password).await?
                }
            }
        }
        _ => {
            let session = login_with_password(native, config, username, password).await?;
            tracing::debug!("i北航密码登录成功");
            session
        }
    };
    let session = Arc::new(session);
    if let Err(e) = save_ticket(app, account, &session.ticket) {
        tracing::warn!("保存 i北航票据失败: {e}");
    }
    app.ibuaa.set(account, session.clone());
    Ok(session)
}

fn native_buaa(e: NativeError) -> BuaaError {
    BuaaError::Other(e.to_string())
}

/// Log in through i北航 native OAuth and bridge into the CAS session of `net`; returns the display name.
/// Any error means the caller should fall back to the plain SSO login.
pub async fn try_login(app: &App, net: Net, student_id: &str, password: &str) -> Result<Option<String>> {
    let account = student_id.trim().to_ascii_uppercase();
    let native = native_client();
    let config = load_config(&native).await.map_err(native_buaa)?;
    let mut session =
        establish(app, &native, &config, &account, student_id.trim(), password, false).await.map_err(native_buaa)?;
    let mut retried = false;
    loop {
        let http = http(app, net, false);
        match bridge(app, &native, &http, net, &session).await {
            Ok(name) => return Ok(name),
            Err(BridgeError::AuthorizeRejected(code)) if !retried => {
                tracing::debug!("i北航原生授权被拒 ({code})，续期后重试");
                retried = true;
                app.ibuaa.clear_if(&account);
                session = establish(app, &native, &config, &account, student_id.trim(), password, true)
                    .await
                    .map_err(native_buaa)?;
            }
            Err(e) => return Err(BuaaError::Other(e.to_string())),
        }
    }
}

/// Authorize an OAuth URL with the i北航 native session (command 131) and return the callback URL.
/// Establishes the session from cache, stored TGT or the account password as needed, and renews once if rejected.
pub async fn authorize_url(app: &App, authorization: &Url) -> Result<Url> {
    let _guard = app.auth.lock().await;
    let account = app.account();
    let password = account.password.as_deref().and_then(|p| app.cipher.decrypt(p));
    let (student_id, Some(password)) = (account.student_id, password) else {
        return Err(BuaaError::LoginFailed("尚未配置北航学号与密码".into()));
    };
    if student_id.is_empty() {
        return Err(BuaaError::LoginFailed("尚未配置北航学号与密码".into()));
    }
    let account_key = student_id.trim().to_ascii_uppercase();
    let native = native_client();
    let config = load_config(&native).await.map_err(native_buaa)?;
    let mut session = establish(app, &native, &config, &account_key, student_id.trim(), &password, false)
        .await
        .map_err(native_buaa)?;
    match authorize(&native, &session, authorization).await {
        Ok(callback) => Ok(callback),
        Err(NativeError::Rejected(code)) => {
            tracing::debug!("i北航原生授权被拒 ({code})，续期后重试");
            app.ibuaa.clear_if(&account_key);
            session = establish(app, &native, &config, &account_key, student_id.trim(), &password, true)
                .await
                .map_err(native_buaa)?;
            authorize(&native, &session, authorization).await.map_err(native_buaa)
        }
        Err(e) => Err(native_buaa(e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crypto_vectors_and_tamper_checks() {
        assert_eq!(fnv1a(b"hello"), 0x4f9f_2cab);
        let key = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
        let iv = [16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31];
        let payload = b"UBAA\x00wire";
        let mut encoded = aes_encrypt_with(&key, payload, iv, 12345).unwrap();
        assert_eq!(
            hex::encode(&encoded),
            "101112131415161718191a1b1c1d1e1f4da9f395acdd721c4622a9df9058092f9f48776174bc6bc5586da77b71224466"
        );
        assert_eq!(aes_decrypt(&key, &encoded).unwrap(), payload);
        let mut altered = encoded.clone();
        altered[20] ^= 1;
        assert!(aes_decrypt(&key, &altered).is_err());
        encoded[0] ^= 1;
        assert!(aes_decrypt(&key, &encoded).is_err());
        assert!(aes_decrypt(&key, &encoded[..31]).is_err());
    }

    #[test]
    fn zlib_limit_rejects_oversized_payloads() {
        let bytes = vec![42; MAX_BYTES];
        assert_eq!(zlib_decompress_bounded(&zlib_compress(&bytes).unwrap()).unwrap(), bytes);
        assert!(zlib_decompress_bounded(&zlib_compress(&vec![0; MAX_BYTES + 1]).unwrap()).is_err());
        assert!(zlib_decompress_bounded(b"invalid").is_err());
    }

    #[test]
    fn wire_frames_and_fields_roundtrip() {
        let mut body = uint(1, 300);
        body.extend(blob(2, b"test"));
        for marker in [PLAIN, ENCRYPTED] {
            let packed = Frame { marker, header: b"head", body: &body }.encode();
            let frame = Frame::decode(&packed).unwrap();
            assert_eq!(frame.marker, marker);
            assert_eq!(frame.header, b"head");
            let fields = message(frame.body).unwrap();
            assert_eq!(fields.required_uint(1).unwrap(), 300);
            assert_eq!(fields.required_blob(2).unwrap(), b"test");
        }
        for bytes in [&[0][..], &[0x0b], &[0x12, 3, 7], &[0x08, 0x80]] {
            assert!(message(bytes).is_err());
        }
        for bytes in [&[PLAIN, 0, 0, 0, 1, PLAIN][..], &[PLAIN, 0, 0, 0, 0, ENCRYPTED], &[0, 0, 0, 0, 0, 0]] {
            assert!(Frame::decode(bytes).is_err());
        }
    }

    #[test]
    fn certificate_keeps_literal_plus_and_errors_are_signed() {
        let certificate = r#"{"content":"a=b&corprsa=+w==&x=y"}"#;
        assert_eq!(certificate_der(certificate).unwrap(), [251]);
        for encoded in [0xffff_f82a, 0xffff_ffff_ffff_f82a] {
            let bytes = uint(1, encoded);
            assert!(matches!(check_result(&message(&bytes).unwrap(), 1), Err(NativeError::Rejected(-2006))));
        }
        let mut data = blob(1003, b"synthetic");
        data.extend(blob(1, [42; 16]));
        assert!(check_st(&message(&data).unwrap()).is_err());
        let data = uint(1, 18);
        assert!(check_challenge(&message(&data).unwrap(), 18).is_err());
        assert!(check_challenge(&message(&data).unwrap(), 17).is_ok());
    }

    #[test]
    fn bridge_redirect_resolution_unwraps_webvpn() {
        let wrapped =
            "https://d.buaa.edu.cn/https/77726476706e69737468656265737421e3e44ed225256951300d8db9d6562d/login";
        let relative = redirect_target(wrapped, "/cas/redirect.html?x=1").unwrap();
        assert_eq!(relative.as_str(), "https://sso.buaa.edu.cn/cas/redirect.html?x=1");
        let absolute = redirect_target(
            "https://d.buaa.edu.cn/https/77726476706e69737468656265737421e3e44ed225256951300d8db9d6562d/login",
            "https://d.buaa.edu.cn/https/77726476706e69737468656265737421e3e44ed225256951300d8db9d6562d/clientredirect?client_name=mc-wx",
        )
        .unwrap();
        assert_eq!(absolute.as_str(), "https://sso.buaa.edu.cn/clientredirect?client_name=mc-wx");
        let direct = redirect_target(
            "https://app.buaa.edu.cn/uc/api/oauth/index",
            "https://open.weixin.qq.com/connect/oauth2/authorize?a=1",
        )
        .unwrap();
        assert_eq!(direct.as_str(), "https://open.weixin.qq.com/connect/oauth2/authorize?a=1");
    }
}
