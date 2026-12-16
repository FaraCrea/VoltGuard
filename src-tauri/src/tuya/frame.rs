//! Framing paket Tuya "55AA" (dipakai protokol LAN v3.1–v3.3 & broadcast UDP).
//!
//! Modul ini sengaja murni (tanpa crypto, tanpa I/O, tanpa dependency luar)
//! supaya logika potong-paketnya bisa dites unit secara terpisah.
//!
//! Format satu frame:
//! ```text
//! 000055AA | seq(4) | cmd(4) | len(4) | payload(len-8) | crc32(4) | 0000AA55
//! ```
//! `len` = panjang payload + 8 (crc + suffix). Frame dari device ke klien
//! biasanya diawali 4 byte return code di depan payload (0 = sukses). Di v3.3
//! payload terenkripsi bisa diawali header versi `"3.3"` + 12 byte nol.

pub const PREFIX: [u8; 4] = [0x00, 0x00, 0x55, 0xAA];
pub const SUFFIX: [u8; 4] = [0x00, 0x00, 0xAA, 0x55];
const HEADER_LEN: usize = 16;
const TRAILER_LEN: usize = 8;
/// Batas wajar panjang frame; di atas ini dianggap sampah/desync.
const MAX_FRAME_LEN: usize = 64 * 1024;

pub const CMD_CONTROL: u32 = 7;
pub const CMD_STATUS: u32 = 8;
pub const CMD_HEART_BEAT: u32 = 9;
pub const CMD_DP_QUERY: u32 = 10;
pub const CMD_CONTROL_NEW: u32 = 13;

/// Nama perintah untuk log & panel Diagnostik.
pub fn cmd_name(cmd: u32) -> &'static str {
    match cmd {
        3 => "SESS_KEY_NEG_START",
        4 => "SESS_KEY_NEG_RESP",
        5 => "SESS_KEY_NEG_FINISH",
        CMD_CONTROL => "CONTROL",
        CMD_STATUS => "STATUS",
        CMD_HEART_BEAT => "HEART_BEAT",
        CMD_DP_QUERY => "DP_QUERY",
        CMD_CONTROL_NEW => "CONTROL_NEW",
        16 => "DP_QUERY_NEW",
        _ => "UNKNOWN",
    }
}

/// Hex penuh (huruf kecil, tanpa spasi) untuk log protokol.
pub fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

/// CRC32 IEEE (sama dengan zlib.crc32 / binascii.crc32 yang dipakai Tuya).
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub seq: u32,
    pub cmd: u32,
    /// `Some` kalau payload diawali return code (frame dari device).
    pub retcode: Option<u32>,
    /// Payload setelah return code & header versi dibuang. Bisa kosong,
    /// JSON polos, atau ciphertext AES-ECB.
    pub body: Vec<u8>,
    /// Byte frame utuh seperti diterima (untuk log hex).
    pub raw: Vec<u8>,
}

/// Bungkus `body` (sudah terenkripsi/siap kirim) jadi satu frame 55AA.
pub fn encode(seq: u32, cmd: u32, body: &[u8]) -> Vec<u8> {
    let length = (body.len() + TRAILER_LEN) as u32;
    let mut packet = Vec::with_capacity(HEADER_LEN + body.len() + TRAILER_LEN);
    packet.extend_from_slice(&PREFIX);
    packet.extend_from_slice(&seq.to_be_bytes());
    packet.extend_from_slice(&cmd.to_be_bytes());
    packet.extend_from_slice(&length.to_be_bytes());
    packet.extend_from_slice(body);
    let crc = crc32(&packet);
    packet.extend_from_slice(&crc.to_be_bytes());
    packet.extend_from_slice(&SUFFIX);
    packet
}

/// Header versi v3.x: `"3.3"` + 12 byte nol (total 15 byte).
pub fn version_header(version: &str) -> Vec<u8> {
    let mut h = version.as_bytes().to_vec();
    h.resize(15, 0);
    h
}

fn be_u32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

fn find_prefix(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == PREFIX)
}

/// Pisahkan payload mentah jadi (retcode, body).
///
/// Return code dikenali dari 3 byte pertama yang nol: payload terenkripsi,
/// header versi ("3.x") dan JSON ('{') tidak pernah diawali 0x00, jadi
/// heuristik ini aman (sama seperti tinytuya).
pub fn split_payload(payload: &[u8]) -> (Option<u32>, Vec<u8>) {
    let (retcode, rest) = if payload.len() >= 4 && payload[..3] == [0, 0, 0] {
        (Some(be_u32(payload)), &payload[4..])
    } else {
        (None, payload)
    };
    // Header versi: "3.x" + 12 byte. Isi 12 byte itu TIDAK selalu nol: plug
    // asli menaruh nomor urut di sana (mis. 000000000000b2e900000001), jadi
    // cukup kenali "3.<digit>" lalu buang tepat 15 byte.
    let rest = if rest.len() >= 15 && rest[0] == b'3' && rest[1] == b'.' && rest[2].is_ascii_digit() {
        &rest[15..]
    } else {
        rest
    };
    (retcode, rest.to_vec())
}

#[derive(Debug, PartialEq, Eq)]
pub enum DecodeError {
    /// CRC tidak cocok (paket rusak); frame dilewati. Berisi byte mentah.
    BadCrc(Vec<u8>),
    /// Suffix salah / panjang tidak masuk akal; buffer di-resync.
    Malformed(&'static str),
}

/// Penampung byte stream TCP. Device bisa mengirim beberapa frame dalam satu
/// `read()` (mis. ack cmd 7 + status cmd 8), atau satu frame terpotong di
/// dua `read()`. `push` + `next_frame` menangani dua kasus itu.
#[derive(Default)]
pub struct FrameReader {
    buf: Vec<u8>,
}

impl FrameReader {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, data: &[u8]) {
        self.buf.extend_from_slice(data);
    }

    /// Ambil satu frame utuh kalau sudah lengkap. `None` = butuh data lagi.
    pub fn next_frame(&mut self) -> Option<Result<Frame, DecodeError>> {
        // Buang sampah sebelum prefix.
        match find_prefix(&self.buf) {
            Some(0) => {}
            Some(i) => {
                self.buf.drain(..i);
            }
            None => {
                // Sisakan 3 byte terakhir, siapa tahu prefix terpotong.
                let keep = self.buf.len().min(3);
                let cut = self.buf.len() - keep;
                self.buf.drain(..cut);
                return None;
            }
        }
        if self.buf.len() < HEADER_LEN {
            return None;
        }
        let length = be_u32(&self.buf[12..16]) as usize;
        if !(TRAILER_LEN..=MAX_FRAME_LEN).contains(&length) {
            self.buf.drain(..4);
            return Some(Err(DecodeError::Malformed("panjang frame tidak masuk akal")));
        }
        let total = HEADER_LEN + length;
        if self.buf.len() < total {
            return None;
        }
        let frame_bytes: Vec<u8> = self.buf.drain(..total).collect();
        if frame_bytes[total - 4..] != SUFFIX {
            return Some(Err(DecodeError::Malformed("suffix 0000aa55 tidak ditemukan")));
        }
        let crc_expected = be_u32(&frame_bytes[total - 8..total - 4]);
        if crc32(&frame_bytes[..total - 8]) != crc_expected {
            return Some(Err(DecodeError::BadCrc(frame_bytes)));
        }
        let (retcode, body) = split_payload(&frame_bytes[HEADER_LEN..total - 8]);
        Some(Ok(Frame {
            seq: be_u32(&frame_bytes[4..8]),
            cmd: be_u32(&frame_bytes[8..12]),
            retcode,
            body,
            raw: frame_bytes,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Frame dari device: retcode + body.
    fn device_frame(seq: u32, cmd: u32, retcode: u32, body: &[u8]) -> Vec<u8> {
        let mut payload = retcode.to_be_bytes().to_vec();
        payload.extend_from_slice(body);
        encode(seq, cmd, &payload)
    }

    #[test]
    fn crc32_matches_zlib() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b""), 0);
    }

    #[test]
    fn encode_then_decode_roundtrip() {
        let pkt = encode(5, CMD_CONTROL, b"hello-cipher-16b");
        let mut r = FrameReader::new();
        r.push(&pkt);
        let f = r.next_frame().unwrap().unwrap();
        assert_eq!(f.seq, 5);
        assert_eq!(f.cmd, CMD_CONTROL);
        assert_eq!(f.retcode, None);
        assert_eq!(f.body, b"hello-cipher-16b");
        assert!(r.next_frame().is_none());
    }

    /// Kasus bug lapangan: plug v3.3 membalas CONTROL dengan frame cmd 8
    /// (STATUS), 107 byte: retcode 0 + header "3.3" + 64 byte ciphertext.
    /// Kode lama gagal membuang retcode+header sehingga ciphertext 83 byte
    /// (bukan kelipatan 16) dikirim ke AES dan dekripsi gagal.
    #[test]
    fn status_reply_to_control_v33() {
        let cipher = [0xABu8; 64];
        let mut body = version_header("3.3");
        body.extend_from_slice(&cipher);
        let pkt = device_frame(1, CMD_STATUS, 0, &body);
        assert_eq!(pkt.len(), 107);

        let mut r = FrameReader::new();
        r.push(&pkt);
        let f = r.next_frame().unwrap().unwrap();
        assert_eq!(f.cmd, CMD_STATUS);
        assert_eq!(f.retcode, Some(0));
        assert_eq!(f.body.len(), 64);
        assert_eq!(f.body, cipher);
    }

    #[test]
    fn empty_ack_then_status_in_one_read() {
        let ack = device_frame(1, CMD_CONTROL, 0, &[]);
        let mut status_body = version_header("3.3");
        status_body.extend_from_slice(&[7u8; 32]);
        let status = device_frame(0, CMD_STATUS, 0, &status_body);

        let mut r = FrameReader::new();
        let mut both = ack.clone();
        both.extend_from_slice(&status);
        r.push(&both);

        let f1 = r.next_frame().unwrap().unwrap();
        assert_eq!((f1.cmd, f1.retcode, f1.body.len()), (CMD_CONTROL, Some(0), 0));
        let f2 = r.next_frame().unwrap().unwrap();
        assert_eq!((f2.cmd, f2.body.len()), (CMD_STATUS, 32));
        assert!(r.next_frame().is_none());
    }

    #[test]
    fn frame_split_across_reads() {
        let pkt = device_frame(3, CMD_DP_QUERY, 0, &[9u8; 48]);
        let mut r = FrameReader::new();
        r.push(&pkt[..10]);
        assert!(r.next_frame().is_none());
        r.push(&pkt[10..40]);
        assert!(r.next_frame().is_none());
        r.push(&pkt[40..]);
        let f = r.next_frame().unwrap().unwrap();
        assert_eq!(f.cmd, CMD_DP_QUERY);
        assert_eq!(f.body.len(), 48);
    }

    #[test]
    fn garbage_before_prefix_is_skipped() {
        let mut data = vec![1, 2, 3, 0x55];
        data.extend_from_slice(&device_frame(2, CMD_HEART_BEAT, 0, &[]));
        let mut r = FrameReader::new();
        r.push(&data);
        let f = r.next_frame().unwrap().unwrap();
        assert_eq!(f.cmd, CMD_HEART_BEAT);
    }

    #[test]
    fn bad_crc_detected() {
        let mut pkt = device_frame(1, CMD_STATUS, 0, &[1u8; 16]);
        let n = pkt.len();
        pkt[n - 6] ^= 0xFF;
        let mut r = FrameReader::new();
        r.push(&pkt);
        assert!(matches!(r.next_frame().unwrap(), Err(DecodeError::BadCrc(_))));
    }

    #[test]
    fn plain_json_after_retcode() {
        let pkt = device_frame(1, CMD_DP_QUERY, 0, br#"{"dps":{"1":true}}"#);
        let mut r = FrameReader::new();
        r.push(&pkt);
        let f = r.next_frame().unwrap().unwrap();
        assert_eq!(f.body, br#"{"dps":{"1":true}}"#);
    }

    /// Regresi dari log proxy: header persis `000055aa 00000000 00000008
    /// 0000005b 00000000 332e33 00..` (seq 0, cmd 8, len 91, retcode 0).
    #[test]
    fn field_capture_header_seq0_cmd8_len91() {
        let mut body = version_header("3.3");
        body.extend_from_slice(&[0x5Cu8; 64]);
        let pkt = device_frame(0, CMD_STATUS, 0, &body);
        assert_eq!(
            hex(&pkt[..35]),
            "000055aa00000000000000080000005b00000000332e33000000000000000000000000"
        );
        let mut r = FrameReader::new();
        r.push(&pkt);
        let f = r.next_frame().unwrap().unwrap();
        assert_eq!((f.seq, f.cmd, f.retcode, f.body.len()), (0, CMD_STATUS, Some(0), 64));
        assert_eq!(f.raw, pkt);
    }

    /// Regresi v0.2.0: frame STATUS asli dari plug (192.168.1.11). 12 byte
    /// setelah "3.3" berisi nomor urut, bukan nol. Dulu header tidak dibuang,
    /// body jadi 63 byte (bukan kelipatan 16) dan dilaporkan "Local Key salah".
    #[test]
    fn real_status_header_with_nonzero_sequence_bytes() {
        let pkt = hex_to_bytes(
            "000055aa00000000000000080000004b00000000332e33000000000000b2e900000001\
             e49a958c93af178df263fbcd1dab861f2119c3b34eeb0178f0bbc05d8bf9625b0c33036bfb7e2c7b35fe5a1bb37672d22025875f0000aa55",
        );
        let mut r = FrameReader::new();
        r.push(&pkt);
        let f = r.next_frame().unwrap().expect("CRC frame asli harus valid");
        assert_eq!((f.seq, f.cmd, f.retcode), (0, CMD_STATUS, Some(0)));
        assert_eq!(f.body.len(), 48, "header 15 byte harus dibuang utuh");
        assert_eq!(hex(&f.body[..4]), "e49a958c");
    }

    #[test]
    fn version_header_is_stripped_whatever_its_padding() {
        let mut p = vec![0, 0, 0, 0];
        p.extend_from_slice(b"3.3");
        p.extend_from_slice(&[0xAB; 12]);
        p.extend_from_slice(&[7u8; 32]);
        let (rc, body) = split_payload(&p);
        assert_eq!(rc, Some(0));
        assert_eq!(body, vec![7u8; 32]);
    }

    fn hex_to_bytes(s: &str) -> Vec<u8> {
        let s: String = s.chars().filter(|c| c.is_ascii_hexdigit()).collect();
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    #[test]
    fn heartbeat_between_ack_and_status() {
        let mut data = device_frame(4, CMD_CONTROL, 0, &[]);
        data.extend_from_slice(&device_frame(0, CMD_HEART_BEAT, 0, &[]));
        let mut sb = version_header("3.3");
        sb.extend_from_slice(&[1u8; 16]);
        data.extend_from_slice(&device_frame(0, CMD_STATUS, 0, &sb));
        let mut r = FrameReader::new();
        r.push(&data);
        let cmds: Vec<u32> = std::iter::from_fn(|| r.next_frame()).map(|f| f.unwrap().cmd).collect();
        assert_eq!(cmds, vec![CMD_CONTROL, CMD_HEART_BEAT, CMD_STATUS]);
    }

    #[test]
    fn nonzero_retcode_kept() {
        let pkt = device_frame(1, CMD_CONTROL, 1, b"");
        let mut r = FrameReader::new();
        r.push(&pkt);
        let f = r.next_frame().unwrap().unwrap();
        assert_eq!(f.retcode, Some(1));
    }
}
