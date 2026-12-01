//! Background thread owning the serial port.

use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant};

use crate::protocol::calibration::CalImage;
use crate::protocol::client::{ClientError, KlsClient, ParamEdit, WriteError};
use crate::protocol::kls::KlsTelemetry;

const POLL_INTERVAL: Duration = Duration::from_millis(100);
/// Poll failures in a row before the link is reported as lost.
const LINK_LOST_AFTER: u32 = 3;

#[derive(Debug)]
pub enum WorkerCommand {
    ScanPorts,
    Connect {
        port_name: String,
        baud_rate: u32,
    },
    Disconnect,
    ReadImage,
    WriteParams {
        expected: Box<CalImage>,
        edits: Vec<ParamEdit>,
    },
}

#[derive(Debug)]
pub enum WorkerEvent {
    PortsDiscovered(Vec<String>),
    /// Port opened; `responding` tells whether a controller answered the handshake.
    Connected {
        port_name: String,
        responding: bool,
    },
    Disconnected,
    /// Controller started or stopped answering telemetry requests.
    Link(bool),
    Telemetry(KlsTelemetry),
    ImageRead(Result<Box<CalImage>, String>),
    WriteDone(Result<Box<CalImage>, WriteError>),
    RawFrame {
        is_tx: bool,
        data: Vec<u8>,
    },
    Error(String),
}

type Client = KlsClient<Box<dyn serialport::SerialPort>>;

struct Worker {
    events: Sender<WorkerEvent>,
    client: Option<Client>,
    telemetry: KlsTelemetry,
    failures: u32,
}

impl Worker {
    fn emit(&self, event: WorkerEvent) {
        let _ = self.events.send(event);
    }

    fn flush_log(&mut self) {
        let log = self.client.as_mut().map(Client::take_log);
        for (is_tx, data) in log.into_iter().flatten() {
            self.emit(WorkerEvent::RawFrame { is_tx, data });
        }
    }

    fn close(&mut self, reason: Option<String>) {
        if self.client.take().is_some() {
            if let Some(reason) = reason {
                self.emit(WorkerEvent::Error(reason));
            }
            self.emit(WorkerEvent::Disconnected);
        }
    }

    fn connect(&mut self, port_name: String, baud_rate: u32) {
        self.close(None);
        self.failures = 0;
        self.telemetry = KlsTelemetry::default();
        let port = serialport::new(&port_name, baud_rate)
            .data_bits(serialport::DataBits::Eight)
            .parity(serialport::Parity::None)
            .stop_bits(serialport::StopBits::One)
            .flow_control(serialport::FlowControl::None)
            .timeout(Duration::from_millis(10))
            .open();
        match port {
            Ok(port) => {
                let mut client = KlsClient::new(port);
                let responding = client.handshake().is_ok();
                self.client = Some(client);
                self.failures = if responding { 0 } else { LINK_LOST_AFTER };
                self.emit(WorkerEvent::Connected {
                    port_name,
                    responding,
                });
            }
            Err(e) => self.emit(WorkerEvent::Error(format!(
                "Failed to open {port_name}: {e}"
            ))),
        }
    }

    fn poll(&mut self) {
        let Some(client) = self.client.as_mut() else {
            return;
        };
        match client.poll_telemetry(&mut self.telemetry) {
            Ok(()) => {
                if self.failures >= LINK_LOST_AFTER {
                    self.emit(WorkerEvent::Link(true));
                }
                self.failures = 0;
                self.emit(WorkerEvent::Telemetry(self.telemetry.clone()));
            }
            Err(ClientError::Io(e)) => self.close(Some(format!("Connection lost: {e}"))),
            Err(_) => {
                self.failures = self.failures.saturating_add(1);
                if self.failures == LINK_LOST_AFTER {
                    self.emit(WorkerEvent::Link(false));
                }
            }
        }
    }

    fn handle(&mut self, command: WorkerCommand) {
        match command {
            WorkerCommand::ScanPorts => {
                let ports = serialport::available_ports().unwrap_or_default();
                self.emit(WorkerEvent::PortsDiscovered(
                    ports.into_iter().map(|p| p.port_name).collect(),
                ));
            }
            WorkerCommand::Connect {
                port_name,
                baud_rate,
            } => self.connect(port_name, baud_rate),
            WorkerCommand::Disconnect => self.close(None),
            WorkerCommand::ReadImage => {
                let result = match self.client.as_mut() {
                    Some(client) => client.read_image().map(Box::new).map_err(|e| e.to_string()),
                    None => Err("not connected".into()),
                };
                self.emit(WorkerEvent::ImageRead(result));
            }
            WorkerCommand::WriteParams { expected, edits } => {
                let result = match self.client.as_mut() {
                    Some(client) => client.write_params(&expected, &edits).map(Box::new),
                    None => Err(WriteError::Aborted(ClientError::Other(
                        "not connected".into(),
                    ))),
                };
                self.emit(WorkerEvent::WriteDone(result));
            }
        }
    }

    fn run(mut self, commands: Receiver<WorkerCommand>) {
        let mut next_poll = Instant::now();
        loop {
            let wait = next_poll.saturating_duration_since(Instant::now());
            match commands.recv_timeout(wait) {
                Ok(command) => self.handle(command),
                Err(RecvTimeoutError::Timeout) => {
                    self.poll();
                    next_poll = Instant::now() + POLL_INTERVAL;
                }
                // UI is gone.
                Err(RecvTimeoutError::Disconnected) => return,
            }
            self.flush_log();
        }
    }
}

pub fn spawn_serial_worker(
    commands: Receiver<WorkerCommand>,
    events: Sender<WorkerEvent>,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        Worker {
            events,
            client: None,
            telemetry: KlsTelemetry::default(),
            failures: 0,
        }
        .run(commands);
    })
}
