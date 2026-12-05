//! SRTP `AES_CM_128_HMAC_SHA1_80` as Zalo's relay calls use it.
//!
//! Master key + salt are the first 30 bytes of the call config's `srtpKey`, or
//! of the call's `sessId` when the config carries none; session keys come from the
//! RFC 3711 key derivation. Ported from zalo-for-linux
//! `native/engines/zcall/native-engine/srtp-aes.js` (BSD-3-Clause, see NOTICE).

use aes::cipher::{generic_array::GenericArray, BlockEncrypt, KeyInit};
use aes::Aes128;
use hmac::{Hmac, Mac};
use sha1::Sha1;
use subtle::ConstantTimeEq;

/// Length of the authentication tag appended to every SRTP packet.
pub const TAG_LEN: usize = 10;

/// Session keys derived from the master key and salt.
#[derive(Clone)]
pub struct SessionKeys {
    pub enc: [u8; 16],
    pub auth: [u8; 20],
    pub salt: [u8; 14],
}

fn aes_cm_expand(key: &[u8; 16], iv: &[u8; 16], n: usize) -> Vec<u8> {
    let cipher = Aes128::new(GenericArray::from_slice(key));
    let mut out = Vec::with_capacity(n + 16);
    let mut counter: u16 = 0;
    while out.len() < n {
        let mut block = *iv;
        block[14] = (counter >> 8) as u8;
        block[15] = counter as u8;
        let mut b = GenericArray::from(block);
        cipher.encrypt_block(&mut b);
        out.extend_from_slice(&b);
        counter = counter.wrapping_add(1);
    }
    out.truncate(n);
    out
}

fn kdf(master_key: &[u8; 16], master_salt: &[u8; 14], label: u8, out_len: usize) -> Vec<u8> {
    let mut x = [0u8; 16];
    x[..14].copy_from_slice(master_salt);
    x[7] ^= label;
    aes_cm_expand(master_key, &x, out_len)
}

impl SessionKeys {
    /// Derive session keys from 30 bytes of master key (16) + master salt (14).
    pub fn from_master(master: &[u8; 30]) -> Self {
        let mut mk = [0u8; 16];
        let mut ms = [0u8; 14];
        mk.copy_from_slice(&master[..16]);
        ms.copy_from_slice(&master[16..30]);
        let mut enc = [0u8; 16];
        let mut auth = [0u8; 20];
        let mut salt = [0u8; 14];
        enc.copy_from_slice(&kdf(&mk, &ms, 0x00, 16));
        auth.copy_from_slice(&kdf(&mk, &ms, 0x01, 20));
        salt.copy_from_slice(&kdf(&mk, &ms, 0x02, 14));
        Self { enc, auth, salt }
    }

    /// Keys of a 1-1 call: the master is the first 30 bytes of `sessId`.
    pub fn from_sess_id(sess_id: &str) -> Option<Self> {
        let b = sess_id.as_bytes();
        let master: [u8; 30] = b.get(..30)?.try_into().ok()?;
        Some(Self::from_master(&master))
    }

    fn packet_iv(&self, ssrc: u32, seq: u16, roc: u32) -> [u8; 16] {
        let index = (u64::from(roc) << 16) | u64::from(seq);
        let shifted = index << 16;
        let mut iv = [0u8; 16];
        iv[4..8].copy_from_slice(&ssrc.to_be_bytes());
        iv[8..16].copy_from_slice(&shifted.to_be_bytes());
        for (i, s) in self.salt.iter().enumerate() {
            iv[i] ^= s;
        }
        iv
    }

    fn tag(&self, header: &[u8], body: &[u8], roc: u32) -> [u8; TAG_LEN] {
        let mut mac = <Hmac<Sha1> as Mac>::new_from_slice(&self.auth).expect("HMAC takes any key length");
        mac.update(header);
        mac.update(body);
        mac.update(&roc.to_be_bytes());
        let full = mac.finalize().into_bytes();
        let mut t = [0u8; TAG_LEN];
        t.copy_from_slice(&full[..TAG_LEN]);
        t
    }

    /// Encrypt `payload` behind `header` (RTP header + extension) and append the tag.
    pub fn protect(&self, header: &[u8], payload: &[u8], seq: u16, ssrc: u32, roc: u32) -> Vec<u8> {
        let ks = aes_cm_expand(&self.enc, &self.packet_iv(ssrc, seq, roc), payload.len());
        let body: Vec<u8> = payload.iter().zip(ks).map(|(p, k)| p ^ k).collect();
        let tag = self.tag(header, &body, roc);
        let mut out = Vec::with_capacity(header.len() + body.len() + TAG_LEN);
        out.extend_from_slice(header);
        out.extend_from_slice(&body);
        out.extend_from_slice(&tag);
        out
    }

    /// Check the tag and decrypt one SRTP packet. `None` when it does not authenticate.
    pub fn unprotect(&self, packet: &[u8], roc: u32) -> Option<Unprotected> {
        let rtp = RtpView::parse(packet)?;
        let payload = &packet[rtp.header_len..];
        if payload.len() < TAG_LEN {
            return None;
        }
        let (body, tag) = payload.split_at(payload.len() - TAG_LEN);
        let want = self.tag(&packet[..rtp.header_len], body, roc);
        if !bool::from(want.ct_eq(tag)) {
            return None;
        }
        let ks = aes_cm_expand(&self.enc, &self.packet_iv(rtp.ssrc, rtp.seq, roc), body.len());
        let plain = body.iter().zip(ks).map(|(b, k)| b ^ k).collect();
        Some(Unprotected { seq: rtp.seq, ssrc: rtp.ssrc, payload_type: rtp.payload_type, payload: plain })
    }
}

impl SessionKeys {
    /// Keys of a group call: the first 30 bytes of `zrtcConfig.srtpKey`.
    pub fn from_group_key(srtp_key: &str) -> Option<Self> {
        Self::from_sess_id(srtp_key)
    }

    /// Group noSeq mode: AES-CM with packet index 0 and no tag, so every
    /// packet of an SSRC uses the same keystream. This is what ZaloCall does.
    pub fn xor_no_seq(&self, ssrc: u32, data: &[u8]) -> Vec<u8> {
        let ks = aes_cm_expand(&self.enc, &self.packet_iv(ssrc, 0, 0), data.len());
        data.iter().zip(ks).map(|(d, k)| d ^ k).collect()
    }

    pub fn protect_no_seq(&self, header: &[u8], payload: &[u8], ssrc: u32) -> Vec<u8> {
        let mut out = Vec::with_capacity(header.len() + payload.len());
        out.extend_from_slice(header);
        out.extend(self.xor_no_seq(ssrc, payload));
        out
    }

    /// No tag to check: garbage decrypts to garbage.
    pub fn unprotect_no_seq(&self, packet: &[u8]) -> Option<Unprotected> {
        let rtp = RtpView::parse(packet)?;
        let payload = self.xor_no_seq(rtp.ssrc, &packet[rtp.header_len..]);
        Some(Unprotected { seq: rtp.seq, ssrc: rtp.ssrc, payload_type: rtp.payload_type, payload })
    }
}

/// A decrypted RTP packet.
#[derive(Debug)]
pub struct Unprotected {
    pub seq: u16,
    pub ssrc: u32,
    pub payload_type: u8,
    pub payload: Vec<u8>,
}

/// The fixed fields of an RTP packet and where its payload starts.
#[derive(Debug, Clone, Copy)]
pub struct RtpView {
    pub seq: u16,
    pub ssrc: u32,
    pub payload_type: u8,
    pub header_len: usize,
}

impl RtpView {
    pub fn parse(buf: &[u8]) -> Option<Self> {
        if buf.len() < 12 {
            return None;
        }
        let csrc = usize::from(buf[0] & 0x0f);
        let ext = buf[0] & 0x10 != 0;
        let mut off = 12 + 4 * csrc;
        if ext {
            let words = u16::from_be_bytes(buf.get(off + 2..off + 4)?.try_into().ok()?);
            off += 4 + 4 * usize::from(words);
        }
        if off > buf.len() {
            return None;
        }
        Some(Self {
            seq: u16::from_be_bytes([buf[2], buf[3]]),
            ssrc: u32::from_be_bytes([buf[8], buf[9], buf[10], buf[11]]),
            payload_type: buf[1] & 0x7f,
            header_len: off,
        })
    }
}

/// Rollover counter estimate for incoming packets (RFC 3711 §3.3.1, simplified).
#[derive(Default)]
pub struct RocTracker {
    last_seq: Option<u16>,
    roc: u32,
}

impl RocTracker {
    /// The ROC to try for `seq`; call [`RocTracker::accept`] once it authenticated.
    pub fn guess(&self, seq: u16) -> u32 {
        match self.last_seq {
            None => self.roc,
            Some(last) => {
                if last > 0xc000 && seq < 0x4000 {
                    self.roc.wrapping_add(1)
                } else if last < 0x4000 && seq > 0xc000 {
                    self.roc.wrapping_sub(1)
                } else {
                    self.roc
                }
            }
        }
    }

    pub fn accept(&mut self, seq: u16, roc: u32) {
        let newer = match self.last_seq {
            None => true,
            Some(last) => roc > self.roc || (roc == self.roc && seq.wrapping_sub(last) < 0x8000),
        };
        if newer {
            self.roc = roc;
            self.last_seq = Some(seq);
        }
    }
}
