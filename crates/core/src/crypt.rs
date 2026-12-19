//! Standard security handler (RC4 40-128, AES-128, AES-256 R5/R6), opened with
//! the empty user password (or the empty owner password).

use crate::object::{Dict, ObjRef, Object};
use aes::cipher::{block_padding::NoPadding, BlockDecryptMut, BlockEncryptMut, KeyIvInit};
use md5::{Digest, Md5};
use sha2::{Sha256, Sha384, Sha512};

const PAD: [u8; 32] = [
    0x28, 0xBF, 0x4E, 0x5E, 0x4E, 0x75, 0x8A, 0x41, 0x64, 0x00, 0x4E, 0x56, 0xFF, 0xFA, 0x01, 0x08, 0x2E, 0x2E, 0x00, 0xB6,
    0xD0, 0x68, 0x3E, 0x80, 0x2F, 0x0C, 0xA9, 0xFE, 0x64, 0x53, 0x69, 0x7A,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    None,
    Rc4,
    Aes128,
    Aes256,
}

pub struct Decryptor {
    key: Vec<u8>,
    stm: Method,
    str_: Method,
    pub encrypt_metadata: bool,
    /// Whether a password was accepted.
    pub verified: bool,
}

pub fn rc4(key: &[u8], data: &mut [u8]) {
    let mut s: [u8; 256] = std::array::from_fn(|i| i as u8);
    let mut j: u8 = 0;
    for i in 0..256 {
        j = j.wrapping_add(s[i]).wrapping_add(key[i % key.len()]);
        s.swap(i, j as usize);
    }
    let (mut i, mut j) = (0u8, 0u8);
    for b in data.iter_mut() {
        i = i.wrapping_add(1);
        j = j.wrapping_add(s[i as usize]);
        s.swap(i as usize, j as usize);
        *b ^= s[(s[i as usize].wrapping_add(s[j as usize])) as usize];
    }
}

fn aes_cbc_decrypt(key: &[u8], data: &[u8]) -> Vec<u8> {
    if data.len() < 32 {
        return Vec::new();
    }
    let (iv, body) = data.split_at(16);
    let n = body.len() / 16 * 16;
    let mut buf = body[..n].to_vec();
    let ok = match key.len() {
        16 => cbc::Decryptor::<aes::Aes128>::new_from_slices(key, iv)
            .ok()
            .and_then(|d| d.decrypt_padded_mut::<NoPadding>(&mut buf).ok().map(|_| ())),
        32 => cbc::Decryptor::<aes::Aes256>::new_from_slices(key, iv)
            .ok()
            .and_then(|d| d.decrypt_padded_mut::<NoPadding>(&mut buf).ok().map(|_| ())),
        _ => None,
    };
    if ok.is_none() {
        return Vec::new();
    }
    // PKCS#7, leniently.
    if let Some(&p) = buf.last() {
        if (1..=16).contains(&p) && buf.len() >= p as usize && buf[buf.len() - p as usize..].iter().all(|&b| b == p) {
            buf.truncate(buf.len() - p as usize);
        }
    }
    buf
}

fn aes256_nopad_decrypt_zero_iv(key: &[u8], data: &[u8]) -> Option<Vec<u8>> {
    let mut buf = data.to_vec();
    let d = cbc::Decryptor::<aes::Aes256>::new_from_slices(key, &[0u8; 16]).ok()?;
    d.decrypt_padded_mut::<NoPadding>(&mut buf).ok()?;
    Some(buf)
}

fn hash_r6(pw: &[u8], salt: &[u8], udata: &[u8], r6: bool) -> Vec<u8> {
    let mut h = Sha256::new();
    h.update(pw);
    h.update(salt);
    h.update(udata);
    let mut k: Vec<u8> = h.finalize().to_vec();
    if !r6 {
        return k;
    }
    let mut i = 0u32;
    loop {
        let mut k1 = Vec::with_capacity(64 * (pw.len() + k.len() + udata.len()));
        for _ in 0..64 {
            k1.extend_from_slice(pw);
            k1.extend_from_slice(&k);
            k1.extend_from_slice(udata);
        }
        let enc = cbc::Encryptor::<aes::Aes128>::new_from_slices(&k[..16], &k[16..32]).unwrap();
        let n = k1.len();
        let e = enc.encrypt_padded_mut::<NoPadding>(&mut k1, n).unwrap().to_vec();
        let m: u32 = e[..16].iter().map(|&b| b as u32).sum::<u32>() % 3;
        k = match m {
            0 => Sha256::digest(&e).to_vec(),
            1 => Sha384::digest(&e).to_vec(),
            _ => Sha512::digest(&e).to_vec(),
        };
        i += 1;
        if i >= 64 && (*e.last().unwrap() as u32) <= i - 32 {
            break;
        }
    }
    k.truncate(32);
    k
}

impl Decryptor {
    /// `password` opens the file as its user or its owner; the empty one is
    /// always tried too.
    pub fn new(enc: &Dict, id0: &[u8], password: &[u8], resolve: &dyn Fn(&Object) -> Object) -> Result<Decryptor, &'static str> {
        let g = |k: &str| enc.get(k).map(resolve);
        if g("Filter").and_then(|o| o.as_name().map(|n| n.to_vec())).as_deref() != Some(b"Standard") {
            return Err("unsupported security handler");
        }
        let v = g("V").and_then(|o| o.as_i64()).unwrap_or(0);
        let r = g("R").and_then(|o| o.as_i64()).unwrap_or(2);
        let o = g("O").and_then(|o| o.as_str_bytes().map(|s| s.to_vec())).unwrap_or_default();
        let u = g("U").and_then(|o| o.as_str_bytes().map(|s| s.to_vec())).unwrap_or_default();
        let p = g("P").and_then(|o| o.as_i64()).unwrap_or(-1) as i32;
        let encrypt_metadata = g("EncryptMetadata").and_then(|o| o.as_bool()).unwrap_or(true);
        let mut len = g("Length").and_then(|o| o.as_i64()).unwrap_or(40) as usize;
        if len > 256 {
            len /= 8; // some writers put bytes... rarely bits*8
        }
        let mut nbytes = if r == 2 { 5 } else { (len / 8).clamp(5, 16) };

        let method_of = |name: Option<Object>| -> Method {
            let Some(name) = name else { return Method::None };
            let Some(n) = name.as_name() else { return Method::None };
            if n == b"Identity" {
                return Method::None;
            }
            let cf = g("CF");
            let cfd = cf.as_ref().and_then(|c| c.as_dict()).and_then(|c| c.get(std::str::from_utf8(n).unwrap_or("")));
            let cfd = cfd.map(resolve);
            match cfd.as_ref().and_then(|d| d.as_dict()).and_then(|d| d.name("CFM")) {
                Some(b"V2") => Method::Rc4,
                Some(b"AESV2") => Method::Aes128,
                Some(b"AESV3") => Method::Aes256,
                Some(b"None") => Method::None,
                _ => Method::Rc4,
            }
        };
        let (stm, str_) = if v >= 4 {
            (method_of(g("StmF")), method_of(g("StrF")))
        } else {
            (Method::Rc4, Method::Rc4)
        };

        if r >= 5 {
            // AES-256.
            if u.len() < 48 || o.len() < 48 {
                return Err("bad U/O");
            }
            let ue = g("UE").and_then(|o| o.as_str_bytes().map(|s| s.to_vec())).unwrap_or_default();
            let oe = g("OE").and_then(|o| o.as_str_bytes().map(|s| s.to_vec())).unwrap_or_default();
            let r6 = r >= 6;
            let open = |pw: &[u8]| {
                let pw = &pw[..pw.len().min(127)];
                if hash_r6(pw, &u[32..40], &[], r6)[..] == u[..32] {
                    let ik = hash_r6(pw, &u[40..48], &[], r6);
                    aes256_nopad_decrypt_zero_iv(&ik, &ue[..ue.len().min(32)])
                } else if hash_r6(pw, &o[32..40], &u[..48], r6)[..] == o[..32] {
                    let ik = hash_r6(pw, &o[40..48], &u[..48], r6);
                    aes256_nopad_decrypt_zero_iv(&ik, &oe[..oe.len().min(32)])
                } else {
                    None
                }
            };
            let key = open(password).or_else(|| open(b""));
            let key = key.ok_or("password required")?;
            return Ok(Decryptor { key, stm, str_, encrypt_metadata, verified: true });
        }

        if v >= 4 && (stm == Method::Aes128 || str_ == Method::Aes128) {
            nbytes = 16;
        }
        let compute_key = |pw: &[u8]| -> Vec<u8> {
            let mut h = Md5::new();
            let mut padded = [0u8; 32];
            let n = pw.len().min(32);
            padded[..n].copy_from_slice(&pw[..n]);
            padded[n..].copy_from_slice(&PAD[..32 - n]);
            h.update(padded);
            h.update(&o[..o.len().min(32)]);
            h.update(p.to_le_bytes());
            h.update(id0);
            if r >= 4 && !encrypt_metadata {
                h.update([0xFF; 4]);
            }
            let mut k = h.finalize().to_vec();
            if r >= 3 {
                for _ in 0..50 {
                    k = Md5::digest(&k[..nbytes]).to_vec();
                }
            }
            k.truncate(nbytes);
            k
        };
        let check_user = |key: &[u8]| -> bool {
            if r == 2 {
                let mut d = PAD;
                rc4(key, &mut d);
                u.len() >= 32 && d[..] == u[..32]
            } else {
                let mut h = Md5::new();
                h.update(PAD);
                h.update(id0);
                let mut d = h.finalize().to_vec();
                rc4(key, &mut d);
                for i in 1..=19u8 {
                    let k2: Vec<u8> = key.iter().map(|b| b ^ i).collect();
                    rc4(&k2, &mut d);
                }
                u.len() >= 16 && d[..16] == u[..16]
            }
        };
        // These revisions take passwords in an 8-bit encoding.
        let narrow: Option<Vec<u8>> = std::str::from_utf8(password).ok().and_then(|p| p.chars().map(|c| u8::try_from(c as u32).ok()).collect());
        let password = narrow.as_deref().unwrap_or(password);
        for pw in [password, b""] {
            let key = compute_key(pw);
            if check_user(&key) {
                return Ok(Decryptor { key, stm, str_, encrypt_metadata, verified: true });
            }
            // As the owner's: recover the user password from /O.
            let mut padded = PAD;
            let n = pw.len().min(32);
            padded[..n].copy_from_slice(&pw[..n]);
            padded[n..].copy_from_slice(&PAD[..32 - n]);
            let mut ok = Md5::digest(padded).to_vec();
            if r >= 3 {
                for _ in 0..50 {
                    ok = Md5::digest(&ok).to_vec();
                }
            }
            ok.truncate(nbytes);
            let mut upw = o[..o.len().min(32)].to_vec();
            if r == 2 {
                rc4(&ok, &mut upw);
            } else {
                for i in (0..=19u8).rev() {
                    let k2: Vec<u8> = ok.iter().map(|b| b ^ i).collect();
                    rc4(&k2, &mut upw);
                }
            }
            let key = compute_key(&upw);
            if check_user(&key) {
                return Ok(Decryptor { key, stm, str_, encrypt_metadata, verified: true });
            }
        }
        // Many broken files still decrypt fine with the empty-password key.
        Ok(Decryptor { key: compute_key(b""), stm, str_, encrypt_metadata, verified: false })
    }

    fn obj_key(&self, id: ObjRef, m: Method) -> Vec<u8> {
        if m == Method::Aes256 {
            return self.key.clone();
        }
        let mut h = Md5::new();
        h.update(&self.key);
        h.update(&id.num.to_le_bytes()[..3]);
        h.update(&id.gen.to_le_bytes()[..2]);
        if m == Method::Aes128 {
            h.update(b"sAlT");
        }
        let mut k = h.finalize().to_vec();
        k.truncate((self.key.len() + 5).min(16));
        k
    }

    fn decrypt(&self, id: ObjRef, m: Method, data: &[u8]) -> Vec<u8> {
        match m {
            Method::None => data.to_vec(),
            Method::Rc4 => {
                let mut d = data.to_vec();
                rc4(&self.obj_key(id, m), &mut d);
                d
            }
            Method::Aes128 | Method::Aes256 => aes_cbc_decrypt(&self.obj_key(id, m), data),
        }
    }

    pub fn decrypt_stream(&self, id: ObjRef, data: &[u8]) -> Vec<u8> {
        self.decrypt(id, self.stm, data)
    }

    pub fn decrypt_string(&self, id: ObjRef, data: &[u8]) -> Vec<u8> {
        self.decrypt(id, self.str_, data)
    }

    pub fn streams_encrypted(&self) -> bool {
        self.stm != Method::None
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn rc4_vector() {
        let mut d = *b"Plaintext";
        super::rc4(b"Key", &mut d);
        assert_eq!(d, [0xBB, 0xF3, 0x16, 0xE8, 0xD9, 0x40, 0xAF, 0x0A, 0xD3]);
    }
}
