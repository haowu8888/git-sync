use std::io::{self, Read};
use std::sync::Mutex;

use anyhow::Result;
use rustls::Connection;

use super::lock;

pub(super) struct Batch {
    pub plain: Vec<u8>,
    pub closed: bool,
    pub wants_write: bool,
}

pub(super) fn decode(conn: &Mutex<Connection>, records: &[u8]) -> Result<Batch> {
    let mut conn = lock(conn);
    let mut pending = records;
    let mut plain = Vec::new();
    loop {
        // 一次 TCP 读取可包含多条记录。再次 read_tls 前必须取空已解密的数据。
        let closed = match conn.reader().read_to_end(&mut plain) {
            Ok(_) => true,
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => false,
            Err(err) => return Err(err.into()),
        };
        if closed || pending.is_empty() {
            return Ok(Batch {
                plain,
                closed,
                wants_write: conn.wants_write(),
            });
        }
        if conn.read_tls(&mut pending)? == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "TLS 未读取剩余数据").into());
        }
        conn.process_new_packets()?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::Identity;
    use crate::tls::{client_config, server_config, Accept, Pinned, SERVER_NAME};
    use rustls::{ClientConnection, ServerConnection};
    use std::io::Write;

    fn records(sender: &mut Connection) -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        while sender.wants_write() {
            sender.write_tls(&mut bytes)?;
        }
        Ok(bytes)
    }

    fn connected() -> Result<(Mutex<Connection>, Mutex<Connection>)> {
        let dir = tempfile::tempdir()?;
        let id = Identity::load_or_create_in(dir.path())?;
        let pinned = || Pinned::new(Accept::Key(id.fingerprint.clone()));
        let client = Mutex::new(Connection::Client(ClientConnection::new(
            client_config(&id, pinned())?,
            SERVER_NAME.try_into()?,
        )?));
        let server = Mutex::new(Connection::Server(ServerConnection::new(server_config(
            &id, pinned(),
        )?)?));
        for (sender, receiver) in [(&client, &server), (&server, &client)].into_iter().cycle() {
            let data = records(&mut lock(sender))?;
            if data.is_empty() {
                break;
            }
            decode(receiver, &data)?;
        }
        assert!(!lock(&client).is_handshaking());
        assert!(!lock(&server).is_handshaking());
        Ok((client, server))
    }

    #[test]
    fn drains_coalesced_records_before_close_notify() -> Result<()> {
        const RECORD_SIZE: usize = 16 * 1024;
        let (client, server) = connected()?;
        let mut expected = Vec::new();
        let mut encrypted = Vec::new();
        for byte in [1, 2, 3] {
            let payload = vec![byte; RECORD_SIZE];
            lock(&server).writer().write_all(&payload)?;
            encrypted.extend(records(&mut lock(&server))?);
            expected.extend(payload);
        }
        lock(&server).send_close_notify();
        encrypted.extend(records(&mut lock(&server))?);
        assert!(encrypted.len() <= crate::tls::TRANSFER_BUFFER_SIZE);
        let batch = decode(&client, &encrypted)?;
        assert!(batch.closed);
        assert_eq!(batch.plain, expected);
        Ok(())
    }
}
