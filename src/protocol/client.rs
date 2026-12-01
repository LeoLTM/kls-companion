//! Request/reply client: reading, writing and verifying the calibration image.

use std::collections::VecDeque;
use std::io;
use std::thread::sleep;
use std::time::{Duration, Instant};

use super::calibration::{CAL_SIZE, CalImage, Encoding, IDENTITY_LEN};
use super::kls::{KlsTelemetry, MAX_DATA, cmd, encode_frame, find_reply};

/// Bytes per IMAGE_WRITE: the 3-byte address header shares the 16-byte payload.
const WRITE_CHUNK: usize = 13;
const READ_CHUNK: usize = 16;

const REPLY_TIMEOUT: Duration = Duration::from_millis(300);
const BURN_TIMEOUT: Duration = Duration::from_secs(3);
/// Silence on the line after which a late reply can no longer be expected.
const QUIET_TIME: Duration = Duration::from_millis(60);

/// Byte transport. `read` returns `Ok(0)` when nothing arrived within its own short timeout.
pub trait Port {
    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()>;
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize>;
    fn clear_input(&mut self) -> io::Result<()>;
}

impl Port for Box<dyn serialport::SerialPort> {
    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        io::Write::write_all(&mut **self, bytes)?;
        io::Write::flush(&mut **self)
    }

    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match io::Read::read(&mut **self, buf) {
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::TimedOut | io::ErrorKind::Interrupted
                ) =>
            {
                Ok(0)
            }
            other => other,
        }
    }

    fn clear_input(&mut self) -> io::Result<()> {
        serialport::SerialPort::clear(&**self, serialport::ClearBuffer::Input)
            .map_err(io::Error::from)
    }
}

#[derive(Debug)]
pub enum ClientError {
    /// The port itself failed (e.g. adapter unplugged).
    Io(io::Error),
    Timeout(u8),
    Other(String),
}

impl std::fmt::Display for ClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "serial port error: {e}"),
            Self::Timeout(c) => write!(f, "no valid reply to command 0x{c:02X}"),
            Self::Other(msg) => f.write_str(msg),
        }
    }
}

impl From<io::Error> for ClientError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

type Result<T> = std::result::Result<T, ClientError>;

/// How a failed write left the controller.
#[derive(Debug)]
pub enum WriteError {
    /// Stopped before the burn command was sent.
    Aborted(ClientError),
    /// The burn command was sent but the result could not be confirmed.
    Unverified(ClientError),
    /// Read-back after burning differs at these offsets.
    Mismatch(Vec<usize>),
}

impl std::fmt::Display for WriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Aborted(e) => write!(f, "Write aborted before burning to flash: {e}"),
            Self::Unverified(e) => write!(
                f,
                "Burn command sent but the result could not be verified: {e}. Read the controller again before driving!"
            ),
            Self::Mismatch(offsets) => write!(
                f,
                "Verification failed at offsets {offsets:?}. Read the controller again before driving!"
            ),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ParamEdit {
    pub offset: u16,
    pub encoding: Encoding,
    pub value: u32,
}

pub struct KlsClient<P> {
    port: P,
    /// Frames sent/received since the last call to `take_log`.
    log: VecDeque<(bool, Vec<u8>)>,
}

impl<P: Port> KlsClient<P> {
    pub fn new(port: P) -> Self {
        Self {
            port,
            log: VecDeque::new(),
        }
    }

    pub fn take_log(&mut self) -> VecDeque<(bool, Vec<u8>)> {
        std::mem::take(&mut self.log)
    }

    fn send(&mut self, cmd: u8, data: &[u8]) -> Result<()> {
        let frame = encode_frame(cmd, data);
        self.port.clear_input()?;
        self.port.write_all(&frame)?;
        self.log.push_back((true, frame));
        Ok(())
    }

    /// Wait for a reply; `Ok(None)` on timeout.
    fn receive(
        &mut self,
        cmd: u8,
        expected_len: Option<usize>,
        timeout: Duration,
    ) -> Result<Option<Vec<u8>>> {
        let start = Instant::now();
        let mut buf = Vec::with_capacity(64);
        let mut chunk = [0u8; 64];
        while start.elapsed() < timeout {
            let n = self.port.read(&mut chunk)?;
            if n == 0 {
                continue;
            }
            buf.extend_from_slice(&chunk[..n]);
            if let Some(frame) = find_reply(&buf, cmd, expected_len) {
                let data = frame[2..frame.len() - 1].to_vec();
                self.log.push_back((false, frame.to_vec()));
                return Ok(Some(data));
            }
        }
        if !buf.is_empty() {
            self.log.push_back((false, buf));
        }
        Ok(None)
    }

    /// Discard input until the line is silent. IMAGE_READ replies carry no address, so a late
    /// reply to a previous request would otherwise be taken for the current block.
    fn drain(&mut self) -> Result<()> {
        let start = Instant::now();
        let mut last = Instant::now();
        let mut chunk = [0u8; 64];
        while last.elapsed() < QUIET_TIME && start.elapsed() < Duration::from_secs(1) {
            if self.port.read(&mut chunk)? > 0 {
                last = Instant::now();
            }
        }
        Ok(())
    }

    fn transact(
        &mut self,
        cmd: u8,
        data: &[u8],
        expected_len: Option<usize>,
        attempts: u32,
    ) -> Result<Vec<u8>> {
        for attempt in 0..attempts {
            if attempt > 0 {
                self.drain()?;
            }
            self.send(cmd, data)?;
            if let Some(reply) = self.receive(cmd, expected_len, REPLY_TIMEOUT)? {
                return Ok(reply);
            }
        }
        self.drain()?;
        Err(ClientError::Timeout(cmd))
    }

    pub fn handshake(&mut self) -> Result<()> {
        self.transact(cmd::HANDSHAKE, &[], None, 2).map(|_| ())
    }

    fn monitor(&mut self, cmd: u8) -> Result<[u8; MAX_DATA]> {
        let data = self.transact(cmd, &[], Some(MAX_DATA), 1)?;
        let mut out = [0; MAX_DATA];
        out.copy_from_slice(&data);
        Ok(out)
    }

    pub fn poll_telemetry(&mut self, telemetry: &mut KlsTelemetry) -> Result<()> {
        let m1 = self.monitor(cmd::MONITOR_1)?;
        let m2 = self.monitor(cmd::MONITOR_2)?;
        telemetry.update_monitor1(&m1);
        telemetry.update_monitor2(&m2);
        Ok(())
    }

    fn flash_open(&mut self) -> Result<()> {
        self.transact(cmd::IMAGE_OPEN, &[], None, 4).map(|_| ())
    }

    fn read_image_once(&mut self) -> Result<CalImage> {
        self.flash_open()?;
        let mut image = [0u8; CAL_SIZE];
        for (i, block) in image.as_chunks_mut::<READ_CHUNK>().0.iter_mut().enumerate() {
            let [hi, lo] = ((i * READ_CHUNK) as u16).to_be_bytes();
            let data = self.transact(
                cmd::IMAGE_READ,
                &[lo, READ_CHUNK as u8, hi],
                Some(READ_CHUNK),
                4,
            )?;
            block.copy_from_slice(&data);
        }
        Ok(CalImage(image))
    }

    /// Read the calibration image until two consecutive reads agree.
    pub fn read_image(&mut self) -> Result<CalImage> {
        let mut previous = self.read_image_once()?;
        for _ in 0..3 {
            let image = self.read_image_once()?;
            if image == previous {
                return Ok(image);
            }
            previous = image;
        }
        Err(ClientError::Other(
            "consecutive reads differ, check wiring and adapter".into(),
        ))
    }

    /// Transfer a whole image to the controller's write buffer.
    fn load_image(&mut self, image: &CalImage) -> Result<()> {
        self.flash_open()?;
        for (i, chunk) in image.0.chunks(WRITE_CHUNK).enumerate() {
            let [hi, lo] = ((i * WRITE_CHUNK) as u16).to_be_bytes();
            let mut data = vec![lo, chunk.len() as u8, hi];
            data.extend_from_slice(chunk);
            self.transact(cmd::IMAGE_WRITE, &data, None, 4)?;
        }
        Ok(())
    }

    /// Apply `edits` to the controller and verify the result.
    ///
    /// `expected` is the image the edits were made on: the write is refused if a different
    /// controller is connected. Bytes not covered by an edit keep the controller's current value.
    pub fn write_params(
        &mut self,
        expected: &CalImage,
        edits: &[ParamEdit],
    ) -> std::result::Result<CalImage, WriteError> {
        let target = self
            .prepare_write(expected, edits)
            .map_err(WriteError::Aborted)?;

        // Point of no return. The burn is never repeated: whether it worked is decided by
        // reading back, even if its acknowledgement got lost.
        let burn = self
            .send(cmd::IMAGE_BURN, &[])
            .and_then(|()| self.receive(cmd::IMAGE_BURN, None, BURN_TIMEOUT))
            .and_then(|_| self.drain());
        burn.map_err(WriteError::Unverified)?;
        sleep(Duration::from_millis(200));

        let mut result = self.read_image();
        for _ in 0..2 {
            if !matches!(result, Err(ClientError::Timeout(_))) {
                break;
            }
            sleep(Duration::from_millis(500));
            result = self.read_image();
        }
        let actual = result.map_err(WriteError::Unverified)?;
        let diff: Vec<usize> = (0..CAL_SIZE)
            .filter(|&i| actual.0[i] != target.0[i])
            .collect();
        if diff.is_empty() {
            Ok(actual)
        } else {
            Err(WriteError::Mismatch(diff))
        }
    }

    fn prepare_write(&mut self, expected: &CalImage, edits: &[ParamEdit]) -> Result<CalImage> {
        expected.check_supported().map_err(ClientError::Other)?;
        if edits.iter().any(|e| (e.offset as usize) < IDENTITY_LEN) {
            return Err(ClientError::Other("identity fields are read-only".into()));
        }
        let m2 = self.monitor(cmd::MONITOR_2)?;
        if m2[2] != 0 || m2[3] != 0 {
            return Err(ClientError::Other("motor is turning".into()));
        }
        let mut target = self.read_image()?;
        if target.identity() != expected.identity() {
            return Err(ClientError::Other(
                "a different controller is connected, read it first".into(),
            ));
        }
        for e in edits {
            target.set(e.offset, e.encoding, e.value);
        }
        self.load_image(&target)?;
        Ok(target)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::calibration::test_image;
    use crate::protocol::oem_params::find_param;

    /// Simulated controller with a write buffer that only reaches flash on IMAGE_BURN.
    struct Sim {
        flash: [u8; CAL_SIZE],
        buffer: [u8; CAL_SIZE],
        rx: VecDeque<u8>,
        burns: u32,
        rpm: u16,
        /// Request counter and the requests to sabotage.
        count: usize,
        drop_reply: Vec<usize>,
        corrupt_reply: Vec<usize>,
        dead_cmd: Option<u8>,
        corrupt_burn: bool,
    }

    impl Sim {
        fn new(image: &CalImage) -> Self {
            Self {
                flash: image.0,
                buffer: [0; CAL_SIZE],
                rx: VecDeque::new(),
                burns: 0,
                rpm: 0,
                count: 0,
                drop_reply: vec![],
                corrupt_reply: vec![],
                dead_cmd: None,
                corrupt_burn: false,
            }
        }
    }

    impl Port for Sim {
        fn write_all(&mut self, f: &[u8]) -> io::Result<()> {
            assert!(find_reply(f, f[0], None).is_some(), "malformed request");
            let d = &f[2..f.len() - 1];
            let reply = match f[0] {
                cmd::HANDSHAKE => vec![0, 0, 1],
                cmd::MONITOR_1 => vec![0; 16],
                cmd::MONITOR_2 => {
                    let mut m = vec![0; 16];
                    m[2..4].copy_from_slice(&self.rpm.to_be_bytes());
                    m
                }
                cmd::IMAGE_OPEN => vec![],
                cmd::IMAGE_READ => {
                    let a = u16::from_be_bytes([d[2], d[0]]) as usize;
                    self.flash[a..a + d[1] as usize].to_vec()
                }
                cmd::IMAGE_WRITE => {
                    let a = u16::from_be_bytes([d[2], d[0]]) as usize;
                    assert_eq!(d.len(), d[1] as usize + 3);
                    self.buffer[a..a + d[1] as usize].copy_from_slice(&d[3..]);
                    vec![]
                }
                cmd::IMAGE_BURN => {
                    self.flash = self.buffer;
                    if self.corrupt_burn {
                        self.flash[300] ^= 0xFF;
                    }
                    self.burns += 1;
                    vec![]
                }
                other => panic!("unknown command 0x{other:02X}"),
            };
            let n = self.count;
            self.count += 1;
            if self.drop_reply.contains(&n) || self.dead_cmd == Some(f[0]) {
                return Ok(());
            }
            let mut frame = encode_frame(f[0], &reply);
            if self.corrupt_reply.contains(&n) {
                let mid = frame.len() / 2;
                frame[mid] ^= 0x55;
            }
            self.rx.extend(frame);
            Ok(())
        }

        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.rx.is_empty() {
                sleep(Duration::from_millis(2));
                return Ok(0);
            }
            // Deliver in small pieces like a real UART.
            let n = buf.len().min(self.rx.len()).min(5);
            for b in &mut buf[..n] {
                *b = self.rx.pop_front().unwrap();
            }
            Ok(n)
        }

        fn clear_input(&mut self) -> io::Result<()> {
            self.rx.clear();
            Ok(())
        }
    }

    fn filled_image() -> CalImage {
        let mut img = test_image("KLS7230S", 0x0109);
        for i in 360..CAL_SIZE {
            img.0[i] = (i * 7) as u8;
        }
        img
    }

    fn edit(key: &str, value: u32) -> ParamEdit {
        let d = find_param(key).unwrap();
        ParamEdit {
            offset: d.offset,
            encoding: d.encoding,
            value,
        }
    }

    #[test]
    fn reads_whole_image() {
        let img = filled_image();
        let mut c = KlsClient::new(Sim::new(&img));
        c.handshake().unwrap();
        assert_eq!(c.read_image().unwrap(), img);
    }

    #[test]
    fn read_survives_lost_and_corrupt_replies() {
        let img = filled_image();
        let mut sim = Sim::new(&img);
        sim.drop_reply = vec![0, 7, 20];
        sim.corrupt_reply = vec![3, 12];
        assert_eq!(KlsClient::new(sim).read_image().unwrap(), img);
    }

    #[test]
    fn write_changes_only_the_edited_fields() {
        let img = filled_image();
        let mut c = KlsClient::new(Sim::new(&img));
        let edits = [
            edit("max_speed", 5000),
            edit("boost", 1),
            edit("accel_time", 12),
        ];
        let after = c.write_params(&img, &edits).unwrap();

        let mut want = img.clone();
        want.0[107..109].copy_from_slice(&5000u16.to_be_bytes());
        want.0[20] |= 0x80;
        want.0[239] = 12;
        assert_eq!(after, want);
        assert_eq!(c.port.flash, want.0);
        assert_eq!(c.port.burns, 1);
    }

    #[test]
    fn write_survives_line_errors() {
        let img = filled_image();
        let mut sim = Sim::new(&img);
        // 1 monitor + 2 x 33 read requests, then IMAGE_OPEN and the write chunks.
        sim.drop_reply = vec![70, 90];
        sim.corrupt_reply = vec![80];
        let mut c = KlsClient::new(sim);
        let after = c.write_params(&img, &[edit("max_speed", 1234)]).unwrap();
        assert_eq!(after.value("max_speed"), Some(1234));
        assert_eq!(c.port.burns, 1);
    }

    #[test]
    fn failed_transfer_never_burns() {
        let img = filled_image();
        let mut sim = Sim::new(&img);
        sim.dead_cmd = Some(cmd::IMAGE_WRITE);
        let mut c = KlsClient::new(sim);
        let err = c.write_params(&img, &[edit("max_speed", 1)]).unwrap_err();
        assert!(matches!(err, WriteError::Aborted(_)));
        assert_eq!((c.port.burns, c.port.flash), (0, img.0));
    }

    #[test]
    fn lost_burn_ack_is_resolved_by_readback() {
        let img = filled_image();
        let mut sim = Sim::new(&img);
        sim.dead_cmd = Some(cmd::IMAGE_BURN);
        let mut c = KlsClient::new(sim);
        assert!(c.write_params(&img, &[edit("max_speed", 99)]).is_ok());
        assert_eq!(c.port.burns, 1);
    }

    #[test]
    fn detects_bad_burn() {
        let img = filled_image();
        let mut sim = Sim::new(&img);
        sim.corrupt_burn = true;
        let err = KlsClient::new(sim)
            .write_params(&img, &[edit("max_speed", 99)])
            .unwrap_err();
        assert!(matches!(err, WriteError::Mismatch(o) if o == [300]));
    }

    #[test]
    fn refuses_unsafe_writes() {
        let img = filled_image();
        let refused = |sim: Sim, expected: &CalImage, e: ParamEdit| {
            let mut c = KlsClient::new(sim);
            let err = c.write_params(expected, &[e]).unwrap_err();
            assert!(matches!(err, WriteError::Aborted(_)), "{err}");
            assert_eq!(c.port.burns, 0);
        };

        let mut spinning = Sim::new(&img);
        spinning.rpm = 300;
        refused(spinning, &img, edit("max_speed", 1));

        let mut other = img.clone();
        other.0[15] ^= 1; // serial number
        refused(Sim::new(&img), &other, edit("max_speed", 1));

        refused(Sim::new(&img), &img, edit("sw_version", 1));

        let foreign = test_image("KAC72300", 0x0109);
        refused(Sim::new(&foreign), &foreign, edit("max_speed", 1));
    }

    /// Read-only smoke test against real hardware:
    /// `KLS_PORT=/dev/ttyUSB0 cargo test hardware_read -- --ignored --nocapture`
    #[test]
    #[ignore = "needs a controller"]
    fn hardware_read() {
        let path = std::env::var("KLS_PORT").expect("set KLS_PORT");
        let port = serialport::new(path, 19200)
            .timeout(Duration::from_millis(10))
            .open()
            .unwrap();
        let mut c = KlsClient::new(port);
        c.handshake().unwrap();
        let mut t = KlsTelemetry::default();
        c.poll_telemetry(&mut t).unwrap();
        println!("{t:?}");
        let image = c.read_image().unwrap();
        println!("{} fw {:04X}", image.module_name(), image.fw_version());
        for d in crate::protocol::oem_params::get_all_param_defs() {
            println!(
                "{:>4} {:<24} {}",
                d.offset,
                d.label,
                image.text(d.offset, d.encoding)
            );
        }
    }
}
