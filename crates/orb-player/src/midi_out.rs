//! MIDI output ports for controller feedback in the standalone app.
//!
//! The stable MIDI input layer feeds OpenRB-338; this small layer sends the APC40 mkII's mode
//! SysEx and LED messages. The backend is midir on native targets and a fake in tests.

/// One output port the backend lists.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Port {
    /// The backend's identifier of the port (unique while it exists).
    pub id: String,
    /// The name the user sees.
    pub name: String,
}

/// An open output.
pub trait Connection: Send {
    /// Sends one complete MIDI message.
    fn send(&mut self, bytes: &[u8]) -> Result<(), String>;
}

/// The MIDI output ports of a platform (or of a test).
pub trait Backend: Send {
    /// The outputs there are now.
    fn ports(&mut self) -> Result<Vec<Port>, String>;
    /// Opens `port`.
    fn connect(&mut self, port: &Port) -> Result<Box<dyn Connection>, String>;
}

#[cfg(not(target_arch = "wasm32"))]
pub mod midir_backend {
    //! The platform's MIDI outputs through midir (CoreMIDI, WinMM, ALSA).

    use super::{Backend, Connection, Port};

    /// The client name the system shows.
    pub const CLIENT: &str = "OpenRB-338";

    /// midir's outputs: one lists them, each connection creates its own client.
    pub struct Midir {
        list: midir::MidiOutput,
    }

    impl Midir {
        pub fn new() -> Result<Self, String> {
            let list = midir::MidiOutput::new(CLIENT).map_err(|e| e.to_string())?;
            Ok(Midir { list })
        }
    }

    impl Backend for Midir {
        fn ports(&mut self) -> Result<Vec<Port>, String> {
            let mut out = Vec::new();
            for p in self.list.ports() {
                if let Ok(name) = self.list.port_name(&p) {
                    out.push(Port { id: p.id(), name });
                }
            }
            Ok(out)
        }

        fn connect(&mut self, port: &Port) -> Result<Box<dyn Connection>, String> {
            let output = midir::MidiOutput::new(CLIENT).map_err(|e| e.to_string())?;
            let p = output
                .find_port_by_id(&port.id)
                .ok_or_else(|| "the output is gone".to_string())?;
            let conn = output
                .connect(&p, "OpenRB-338 controller")
                .map_err(|e| e.to_string())?;
            Ok(Box::new(MidirConnection { conn }))
        }
    }

    struct MidirConnection {
        conn: midir::MidiOutputConnection,
    }

    impl Connection for MidirConnection {
        fn send(&mut self, bytes: &[u8]) -> Result<(), String> {
            self.conn.send(bytes).map_err(|e| e.to_string())
        }
    }
}
