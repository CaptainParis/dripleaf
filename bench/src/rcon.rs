//! A small RCON client, enough to send server commands.

use std::{
    io::{self, Read, Write},
    net::{SocketAddr, TcpStream},
    time::Duration,
};

pub struct Rcon {
    stream: TcpStream,
    next_id: i32,
}

impl Rcon {
    pub fn connect(addr: SocketAddr, password: &str) -> io::Result<Self> {
        let stream = TcpStream::connect_timeout(&addr, Duration::from_secs(5))?;
        stream.set_read_timeout(Some(Duration::from_secs(20)))?;
        stream.set_write_timeout(Some(Duration::from_secs(5)))?;
        let mut r = Self { stream, next_id: 1 };
        let id = r.send(3, password)?;
        let (rid, _) = r.read_packet()?;
        if rid != id {
            return Err(io::Error::other("rcon login refused"));
        }
        Ok(r)
    }

    /// Send one command and return the reply text.
    pub fn cmd(&mut self, command: &str) -> io::Result<String> {
        let id = self.send(2, command)?;
        let (rid, body) = self.read_packet()?;
        if rid != id {
            return Err(io::Error::other(format!("rcon reply id {rid}, sent {id}")));
        }
        Ok(body)
    }

    fn send(&mut self, kind: i32, body: &str) -> io::Result<i32> {
        let id = self.next_id;
        self.next_id += 1;
        let mut p = Vec::with_capacity(14 + body.len());
        p.extend_from_slice(&((10 + body.len()) as i32).to_le_bytes());
        p.extend_from_slice(&id.to_le_bytes());
        p.extend_from_slice(&kind.to_le_bytes());
        p.extend_from_slice(body.as_bytes());
        p.extend_from_slice(&[0, 0]);
        self.stream.write_all(&p)?;
        Ok(id)
    }

    fn read_packet(&mut self) -> io::Result<(i32, String)> {
        let mut len = [0u8; 4];
        self.stream.read_exact(&mut len)?;
        let len = i32::from_le_bytes(len);
        if !(10..=1 << 20).contains(&len) {
            return Err(io::Error::other(format!("bad rcon packet length {len}")));
        }
        let mut buf = vec![0u8; len as usize];
        self.stream.read_exact(&mut buf)?;
        let id = i32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
        Ok((id, String::from_utf8_lossy(&buf[8..buf.len() - 2]).into_owned()))
    }
}
