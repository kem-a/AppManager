//! What every fetch shares.

use gio::prelude::*;
use soup::prelude::*;

use crate::app_constants::APPLICATION_VERSION;
use crate::error::{Error, Result};

pub fn user_agent() -> String {
    format!("AppManager/{APPLICATION_VERSION}")
}

pub fn session(timeout: u32) -> soup::Session {
    let session = soup::Session::new();
    session.set_timeout(timeout);
    session.set_user_agent(&user_agent());
    session
}

pub fn message(method: &str, url: &str) -> Result<soup::Message> {
    soup::Message::new(method, url).map_err(|e| Error::failed(e.to_string()))
}

/// The number, also for codes libsoup has no name for.
pub fn status(message: &soup::Message) -> u32 {
    message.property("status-code")
}

/// The whole body, None when it is longer than `limit`.
pub fn read_all(
    input: &impl IsA<gio::InputStream>,
    limit: usize,
    cancellable: Option<&gio::Cancellable>,
) -> Result<Option<Vec<u8>>> {
    let mut data = Vec::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = input.read(&mut buffer[..], cancellable)?;
        if read == 0 {
            break;
        }
        if data.len() + read > limit {
            return Ok(None);
        }
        data.extend_from_slice(&buffer[..read]);
    }
    input.close(cancellable)?;
    Ok(Some(data))
}
