use crate::protocol::{Request, Response};
use anyhow::{Context, Result};
use std::{io::Write, os::unix::net::UnixStream};

pub fn send(request: Request) -> Result<Response> {
    let mut stream =
        UnixStream::connect(crate::paths::socket()?).context("connecting to rlurmd")?;
    serde_json::to_writer(&mut stream, &request)?;
    stream.write_all(b"\n")?;
    Ok(serde_json::from_reader(std::io::BufReader::new(stream))?)
}
