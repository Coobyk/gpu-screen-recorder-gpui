use std::collections::HashMap;
use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::encoder::{annexb_to_avcc, build_avcc_config, extract_h264_sps_pps};
use super::types::{
    AAC_LC_48KHZ_STEREO_ASC, EncodedAudioPacket, EncodedVideoCodec, EncodedVideoPacket,
    StreamConfig,
};

const RTMP_VERSION: u8 = 3;
const RTMP_HANDSHAKE_SIZE: usize = 1536;
const OUT_CHUNK_SIZE: usize = 4096;
const CONTROL_SET_CHUNK_SIZE: u8 = 1;
const CONTROL_ABORT_MESSAGE: u8 = 2;
const CONTROL_WINDOW_ACK_SIZE: u8 = 5;
const CONTROL_SET_PEER_BANDWIDTH: u8 = 6;
const CONTROL_USER_CONTROL: u8 = 4;
const MESSAGE_COMMAND_AMF0: u8 = 20;
const MESSAGE_COMMAND_AMF3: u8 = 17;
const MESSAGE_AUDIO: u8 = 8;
const MESSAGE_VIDEO: u8 = 9;
const MESSAGE_DATA_AMF0: u8 = 18;
const CONTROL_READ_POLL_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RtmpUrl {
    pub host: String,
    pub port: u16,
    pub app: String,
    pub stream_key: String,
}

pub fn parse_rtmp_url(url: &str) -> Result<RtmpUrl, String> {
    let without_scheme = url
        .strip_prefix("rtmp://")
        .ok_or_else(|| "RTMP URL must start with rtmp://".to_string())?;
    let (authority, path) = without_scheme
        .split_once('/')
        .ok_or_else(|| "RTMP URL is missing an application path".to_string())?;
    if authority.is_empty() {
        return Err("RTMP URL is missing a host".to_string());
    }
    let (host, port) = if let Some(rest) = authority.strip_prefix('[') {
        let Some((host, after)) = rest.split_once(']') else {
            return Err("RTMP URL has an unterminated IPv6 host".to_string());
        };
        if after.is_empty() {
            (host.to_string(), 1935)
        } else if let Some(port) = after.strip_prefix(':') {
            (
                host.to_string(),
                port.parse::<u16>()
                    .map_err(|_| "invalid RTMP port".to_string())?,
            )
        } else {
            return Err("unexpected characters after IPv6 RTMP host".to_string());
        }
    } else if authority.matches(':').count() == 1 {
        let (host, port) = authority.rsplit_once(':').expect("single colon checked");
        (
            host.to_string(),
            port.parse::<u16>()
                .map_err(|_| "invalid RTMP port".to_string())?,
        )
    } else {
        (authority.to_string(), 1935)
    };
    let path = path.trim_matches('/');
    let (app, stream_key) = path
        .split_once('/')
        .ok_or_else(|| "RTMP URL must contain both an application and a stream key".to_string())?;
    if host.is_empty() || app.is_empty() || stream_key.is_empty() {
        return Err("RTMP URL host, application, and stream key must be non-empty".to_string());
    }
    Ok(RtmpUrl {
        host,
        port,
        app: app.to_string(),
        stream_key: stream_key.to_string(),
    })
}

#[derive(Clone, Debug, PartialEq)]
enum Amf0Value {
    Number(f64),
    Bool(bool),
    String(String),
    Null,
    Undefined,
    Object(Vec<(String, Amf0Value)>),
    EcmaArray(Vec<(String, Amf0Value)>),
    StrictArray(Vec<Amf0Value>),
}

fn write_amf0_string_payload(value: &str, out: &mut Vec<u8>) {
    out.extend_from_slice(&(value.len() as u16).to_be_bytes());
    out.extend_from_slice(value.as_bytes());
}

fn write_amf0_value(value: &Amf0Value, out: &mut Vec<u8>) {
    match value {
        Amf0Value::Number(number) => {
            out.push(0x00);
            out.extend_from_slice(&number.to_be_bytes());
        }
        Amf0Value::Bool(boolean) => {
            out.push(0x01);
            out.push(*boolean as u8);
        }
        Amf0Value::String(string) => {
            out.push(0x02);
            write_amf0_string_payload(string, out);
        }
        Amf0Value::Object(properties) => {
            out.push(0x03);
            for (name, value) in properties {
                write_amf0_string_payload(name, out);
                write_amf0_value(value, out);
            }
            out.extend_from_slice(&[0, 0, 0x09]);
        }
        Amf0Value::Null => out.push(0x05),
        Amf0Value::Undefined => out.push(0x06),
        Amf0Value::EcmaArray(properties) => {
            out.push(0x08);
            out.extend_from_slice(&(properties.len() as u32).to_be_bytes());
            for (name, value) in properties {
                write_amf0_string_payload(name, out);
                write_amf0_value(value, out);
            }
            out.extend_from_slice(&[0, 0, 0x09]);
        }
        Amf0Value::StrictArray(values) => {
            out.push(0x0a);
            out.extend_from_slice(&(values.len() as u32).to_be_bytes());
            for value in values {
                write_amf0_value(value, out);
            }
        }
    }
}

fn encode_amf0_command(name: &str, transaction_id: f64, values: &[Amf0Value]) -> Vec<u8> {
    let mut out = Vec::new();
    write_amf0_value(&Amf0Value::String(name.to_string()), &mut out);
    write_amf0_value(&Amf0Value::Number(transaction_id), &mut out);
    for value in values {
        write_amf0_value(value, &mut out);
    }
    out
}

struct Amf0Parser<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Amf0Parser<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], String> {
        if self.pos + len > self.data.len() {
            return Err("truncated AMF0 value".to_string());
        }
        let out = &self.data[self.pos..self.pos + len];
        self.pos += len;
        Ok(out)
    }

    fn u8(&mut self) -> Result<u8, String> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, String> {
        Ok(u16::from_be_bytes(self.take(2)?.try_into().unwrap()))
    }

    fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_be_bytes(self.take(4)?.try_into().unwrap()))
    }

    fn string_payload(&mut self) -> Result<String, String> {
        let len = self.u16()? as usize;
        let bytes = self.take(len)?;
        String::from_utf8(bytes.to_vec()).map_err(|_| "invalid UTF-8 in AMF0 string".to_string())
    }

    fn value(&mut self) -> Result<Amf0Value, String> {
        match self.u8()? {
            0x00 => {
                let bytes = self.take(8)?;
                Ok(Amf0Value::Number(f64::from_be_bytes(
                    bytes.try_into().unwrap(),
                )))
            }
            0x01 => Ok(Amf0Value::Bool(self.u8()? != 0)),
            0x02 => Ok(Amf0Value::String(self.string_payload()?)),
            0x03 => {
                let mut properties = Vec::new();
                loop {
                    if self.pos + 3 <= self.data.len()
                        && self.data[self.pos..self.pos + 3] == [0, 0, 0x09]
                    {
                        self.pos += 3;
                        break;
                    }
                    let name = self.string_payload()?;
                    let value = self.value()?;
                    properties.push((name, value));
                }
                Ok(Amf0Value::Object(properties))
            }
            0x05 => Ok(Amf0Value::Null),
            0x06 => Ok(Amf0Value::Undefined),
            0x08 => {
                let count = self.u32()? as usize;
                let mut properties = Vec::with_capacity(count);
                loop {
                    if self.pos + 3 <= self.data.len()
                        && self.data[self.pos..self.pos + 3] == [0, 0, 0x09]
                    {
                        self.pos += 3;
                        break;
                    }
                    let name = self.string_payload()?;
                    let value = self.value()?;
                    properties.push((name, value));
                }
                Ok(Amf0Value::EcmaArray(properties))
            }
            0x0a => {
                let count = self.u32()? as usize;
                let mut values = Vec::with_capacity(count);
                for _ in 0..count {
                    values.push(self.value()?);
                }
                Ok(Amf0Value::StrictArray(values))
            }
            0x0b => {
                let _ = self.take(10)?;
                Ok(Amf0Value::Undefined)
            }
            0x0c => {
                let len = self.u32()? as usize;
                let bytes = self.take(len)?;
                Ok(Amf0Value::String(
                    String::from_utf8(bytes.to_vec())
                        .map_err(|_| "invalid UTF-8 in AMF0 long string".to_string())?,
                ))
            }
            other => Err(format!("unsupported AMF0 type 0x{other:02x}")),
        }
    }

    fn all_values(&mut self) -> Result<Vec<Amf0Value>, String> {
        let mut values = Vec::new();
        while self.pos < self.data.len() {
            values.push(self.value()?);
        }
        Ok(values)
    }
}

fn encode_rtmp_message(
    chunk_stream_id: u32,
    message_type: u8,
    message_stream_id: u32,
    timestamp: u32,
    payload: &[u8],
    chunk_size: usize,
) -> Vec<u8> {
    let mut out = Vec::new();
    let extended = timestamp >= 0xff_ff_ff;
    let timestamp_field = if extended { 0xff_ff_ff } else { timestamp };
    out.push(chunk_stream_id as u8);
    out.extend_from_slice(&timestamp_field.to_be_bytes()[1..]);
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes()[1..]);
    out.push(message_type);
    out.extend_from_slice(&message_stream_id.to_le_bytes());
    if extended {
        out.extend_from_slice(&timestamp.to_be_bytes());
    }
    let mut offset = 0usize;
    while offset < payload.len() {
        let take = (payload.len() - offset).min(chunk_size);
        out.extend_from_slice(&payload[offset..offset + take]);
        offset += take;
        if offset < payload.len() {
            out.push(0xc0 | chunk_stream_id as u8);
            if extended {
                out.extend_from_slice(&timestamp.to_be_bytes());
            }
        }
    }
    out
}

#[derive(Clone, Debug)]
struct RtmpMessage {
    message_type: u8,
    _stream_id: u32,
    _timestamp: u32,
    payload: Vec<u8>,
}

#[derive(Clone, Debug, Default)]
struct ChunkState {
    timestamp: u32,
    timestamp_delta: u32,
    length: usize,
    message_type: u8,
    stream_id: u32,
    payload: Vec<u8>,
    chunk_payload_read: usize,
    in_progress: bool,
    has_header: bool,
    extended_timestamp: bool,
}

struct ParsedChunkHeader {
    format: u8,
    chunk_stream_id: u32,
    total_len: usize,
    timestamp_field: u32,
    timestamp_delta_field: u32,
    length: Option<usize>,
    message_type: Option<u8>,
    stream_id: Option<u32>,
    extended_timestamp: bool,
    extended_timestamp_value: Option<u32>,
}

struct ChunkReader {
    states: HashMap<u32, ChunkState>,
    in_chunk_size: usize,
    active_chunk_stream: Option<u32>,
    input: Vec<u8>,
    input_pos: usize,
}

impl ChunkReader {
    fn new() -> Self {
        Self {
            states: HashMap::new(),
            in_chunk_size: 128,
            active_chunk_stream: None,
            input: Vec::new(),
            input_pos: 0,
        }
    }

    fn buffered(&self) -> &[u8] {
        &self.input[self.input_pos..]
    }

    fn consume_buffered(&mut self, len: usize) {
        self.input_pos += len;
        if self.input_pos == self.input.len() {
            self.input.clear();
            self.input_pos = 0;
        } else if self.input_pos >= 4096 {
            self.input.drain(..self.input_pos);
            self.input_pos = 0;
        }
    }

    fn append_input(&mut self, bytes: &[u8]) {
        if self.input_pos > 0 {
            self.input.drain(..self.input_pos);
            self.input_pos = 0;
        }
        self.input.extend_from_slice(bytes);
    }

    fn peek_chunk_header(&self) -> Result<Option<ParsedChunkHeader>, String> {
        let data = self.buffered();
        let Some(&first) = data.first() else {
            return Ok(None);
        };
        let format = first >> 6;
        let basic_len = match first & 0x3f {
            0 => 2,
            1 => 3,
            _ => 1,
        };
        if data.len() < basic_len {
            return Ok(None);
        }
        let chunk_stream_id = match first & 0x3f {
            0 => 64 + data[1] as u32,
            1 => 64 + data[1] as u32 + 256 * data[2] as u32,
            id => id as u32,
        };
        let message_header_len = match format {
            0 => 11,
            1 => 7,
            2 => 3,
            3 => 0,
            _ => unreachable!(),
        };
        if data.len() < basic_len + message_header_len {
            return Ok(None);
        }
        let header = &data[basic_len..basic_len + message_header_len];
        let mut timestamp_field = 0u32;
        let mut timestamp_delta_field = 0u32;
        let mut length = None;
        let mut message_type = None;
        let mut stream_id = None;
        match format {
            0 => {
                timestamp_field = u32::from_be_bytes([0, header[0], header[1], header[2]]);
                length = Some(u32::from_be_bytes([0, header[3], header[4], header[5]]) as usize);
                message_type = Some(header[6]);
                stream_id = Some(u32::from_le_bytes(header[7..11].try_into().unwrap()));
            }
            1 => {
                timestamp_delta_field = u32::from_be_bytes([0, header[0], header[1], header[2]]);
                length = Some(u32::from_be_bytes([0, header[3], header[4], header[5]]) as usize);
                message_type = Some(header[6]);
            }
            2 => {
                timestamp_delta_field = u32::from_be_bytes([0, header[0], header[1], header[2]]);
            }
            3 => {}
            _ => unreachable!(),
        }

        let extended_timestamp = match format {
            0 => timestamp_field == 0xff_ff_ff,
            1 | 2 => timestamp_delta_field == 0xff_ff_ff,
            3 => self
                .states
                .get(&chunk_stream_id)
                .is_some_and(|state| state.extended_timestamp),
            _ => unreachable!(),
        };
        let total_len = basic_len + message_header_len + usize::from(extended_timestamp) * 4;
        if data.len() < total_len {
            return Ok(None);
        }
        let extended_timestamp_value = if extended_timestamp {
            let offset = basic_len + message_header_len;
            Some(u32::from_be_bytes(
                data[offset..offset + 4].try_into().unwrap(),
            ))
        } else {
            None
        };
        Ok(Some(ParsedChunkHeader {
            format,
            chunk_stream_id,
            total_len,
            timestamp_field,
            timestamp_delta_field,
            length,
            message_type,
            stream_id,
            extended_timestamp,
            extended_timestamp_value,
        }))
    }

    fn apply_chunk_header(&mut self, header: &ParsedChunkHeader) -> Result<(), String> {
        let prior = self.states.get(&header.chunk_stream_id);
        if header.format != 3 && prior.is_some_and(|state| state.in_progress) {
            return Err(
                "RTMP peer interleaved a new chunk header inside an unfinished message".to_string(),
            );
        }
        if header.format != 0 && !prior.is_some_and(|state| state.has_header) {
            return Err(format!(
                "RTMP fmt{} chunk arrived before a fmt0 header",
                header.format
            ));
        }

        let state = self.states.entry(header.chunk_stream_id).or_default();
        match header.format {
            0 => {
                state.timestamp = header
                    .extended_timestamp_value
                    .unwrap_or(header.timestamp_field);
                state.timestamp_delta = 0;
                state.length = header.length.unwrap_or(0);
                state.message_type = header.message_type.unwrap_or(0);
                state.stream_id = header.stream_id.unwrap_or(0);
                state.payload.clear();
                state.in_progress = true;
                state.has_header = true;
                state.extended_timestamp = header.extended_timestamp;
            }
            1 | 2 => {
                let timestamp_delta = header
                    .extended_timestamp_value
                    .unwrap_or(header.timestamp_delta_field);
                state.timestamp = state.timestamp.wrapping_add(timestamp_delta);
                state.timestamp_delta = timestamp_delta;
                if header.format == 1 {
                    state.length = header.length.unwrap_or(state.length);
                    state.message_type = header.message_type.unwrap_or(state.message_type);
                }
                state.payload.clear();
                state.in_progress = true;
                state.extended_timestamp = header.extended_timestamp;
            }
            3 => {
                if !state.in_progress {
                    state.timestamp = state.timestamp.wrapping_add(state.timestamp_delta);
                    state.payload.clear();
                    state.in_progress = true;
                }
            }
            _ => unreachable!(),
        }
        state.chunk_payload_read = 0;
        Ok(())
    }

    fn consume_active_payload(&mut self) -> Option<RtmpMessage> {
        let chunk_stream_id = self.active_chunk_stream?;
        let buffered_len = self.input.len() - self.input_pos;
        let take = {
            let state = self
                .states
                .get(&chunk_stream_id)
                .expect("active chunk state must exist");
            let remaining_message = state.length.saturating_sub(state.payload.len());
            let remaining_chunk = self.in_chunk_size.saturating_sub(state.chunk_payload_read);
            remaining_message.min(remaining_chunk).min(buffered_len)
        };
        if take > 0 {
            let start = self.input_pos;
            let end = start + take;
            {
                let state = self
                    .states
                    .get_mut(&chunk_stream_id)
                    .expect("active chunk state must exist");
                state.payload.extend_from_slice(&self.input[start..end]);
                state.chunk_payload_read += take;
            }
            self.consume_buffered(take);
        }

        let (chunk_finished, complete_message) = {
            let in_chunk_size = self.in_chunk_size;
            let state = self
                .states
                .get_mut(&chunk_stream_id)
                .expect("active chunk state must exist");
            if state.payload.len() >= state.length {
                let message = RtmpMessage {
                    message_type: state.message_type,
                    _stream_id: state.stream_id,
                    _timestamp: state.timestamp,
                    payload: state.payload.clone(),
                };
                state.payload.clear();
                state.chunk_payload_read = 0;
                state.in_progress = false;
                (true, Some(message))
            } else {
                (state.chunk_payload_read >= in_chunk_size, None)
            }
        };
        if chunk_finished {
            self.active_chunk_stream = None;
        }
        complete_message
    }

    fn next_buffered_message(&mut self) -> Result<Option<RtmpMessage>, String> {
        loop {
            if self.active_chunk_stream.is_some() {
                if let Some(message) = self.consume_active_payload() {
                    return Ok(Some(message));
                }
                if self.active_chunk_stream.is_some() {
                    return Ok(None);
                }
            }

            let Some(header) = self.peek_chunk_header()? else {
                return Ok(None);
            };
            self.consume_buffered(header.total_len);
            self.apply_chunk_header(&header)?;
            self.active_chunk_stream = Some(header.chunk_stream_id);
        }
    }

    fn read_message(&mut self, socket: &mut TcpStream) -> Result<Option<RtmpMessage>, String> {
        if let Some(message) = self.next_buffered_message()? {
            return Ok(Some(message));
        }
        let mut incoming = [0u8; 8192];
        match socket.read(&mut incoming) {
            Ok(0) => Err("RTMP connection closed while reading chunks".to_string()),
            Ok(read) => {
                self.append_input(&incoming[..read]);
                self.next_buffered_message()
            }
            Err(err)
                if matches!(
                    err.kind(),
                    ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                ) =>
            {
                Ok(None)
            }
            Err(err) => Err(format!("RTMP chunk read failed: {err}")),
        }
    }
}

fn random_bytes(len: usize) -> Vec<u8> {
    let mut seed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or(0x9e3779b97f4a7c15);
    let mut out = Vec::with_capacity(len);
    while out.len() < len {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        out.extend_from_slice(&seed.to_le_bytes());
    }
    out.truncate(len);
    out
}

fn object_value(properties: Vec<(&str, Amf0Value)>) -> Amf0Value {
    Amf0Value::Object(
        properties
            .into_iter()
            .map(|(name, value)| (name.to_string(), value))
            .collect(),
    )
}

fn ecma_value(properties: Vec<(&str, Amf0Value)>) -> Amf0Value {
    Amf0Value::EcmaArray(
        properties
            .into_iter()
            .map(|(name, value)| (name.to_string(), value))
            .collect(),
    )
}

fn object_property<'a>(value: &'a Amf0Value, wanted: &str) -> Option<&'a Amf0Value> {
    let properties = match value {
        Amf0Value::Object(properties) | Amf0Value::EcmaArray(properties) => properties,
        _ => return None,
    };
    properties
        .iter()
        .find(|(name, _)| name == wanted)
        .map(|(_, value)| value)
}

fn string_value(value: Option<&Amf0Value>) -> Option<&str> {
    match value {
        Some(Amf0Value::String(value)) => Some(value),
        _ => None,
    }
}

fn command_info(values: &[Amf0Value]) -> (Option<&str>, Option<&str>) {
    let mut level = None;
    let mut code = None;
    for value in values.iter().skip(2) {
        if matches!(value, Amf0Value::Object(_) | Amf0Value::EcmaArray(_)) {
            level = level.or_else(|| string_value(object_property(value, "level")));
            code = code.or_else(|| string_value(object_property(value, "code")));
        }
    }
    (level, code)
}

fn command_name(values: &[Amf0Value]) -> Option<&str> {
    values.first().and_then(|value| match value {
        Amf0Value::String(name) => Some(name.as_str()),
        _ => None,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum PublishStatus {
    NotPublish,
    Started,
    Rejected(String),
}

fn classify_publish_status(values: &[Amf0Value]) -> PublishStatus {
    if command_name(values) == Some("_error") {
        return PublishStatus::Rejected(format!("RTMP publish returned _error: {values:?}"));
    }
    if command_name(values) != Some("onStatus") {
        return PublishStatus::NotPublish;
    }

    let (level, code) = command_info(values);
    if level == Some("error") {
        return PublishStatus::Rejected(format!(
            "RTMP publish was rejected by the server: {values:?}"
        ));
    }
    match code {
        Some("NetStream.Publish.Start") => PublishStatus::Started,
        Some(code) if code.starts_with("NetStream.Publish") => PublishStatus::Rejected(format!(
            "RTMP publish was not accepted ({code}): {values:?}"
        )),
        _ => PublishStatus::NotPublish,
    }
}

fn control_plane_failure(values: &[Amf0Value]) -> Option<String> {
    match classify_publish_status(values) {
        PublishStatus::Rejected(err) => Some(err),
        _ if command_name(values) == Some("_error") => {
            Some(format!("RTMP server returned _error: {values:?}"))
        }
        _ => {
            let (level, _) = command_info(values);
            if command_name(values) == Some("onStatus") && level == Some("error") {
                Some(format!("RTMP server reported an error: {values:?}"))
            } else {
                None
            }
        }
    }
}

fn build_metadata(config: &StreamConfig) -> Vec<u8> {
    let metadata = ecma_value(vec![
        ("width", Amf0Value::Number(config.width as f64)),
        ("height", Amf0Value::Number(config.height as f64)),
        ("framerate", Amf0Value::Number(config.fps as f64)),
        (
            "videodatarate",
            Amf0Value::Number(config.bitrate_bps as f64 / 1000.0),
        ),
        ("videocodecid", Amf0Value::Number(7.0)),
        (
            "audiodatarate",
            Amf0Value::Number(config.audio_bitrate_bps as f64 / 1000.0),
        ),
        ("audiosamplerate", Amf0Value::Number(48_000.0)),
        ("stereo", Amf0Value::Bool(true)),
        ("audiocodecid", Amf0Value::Number(10.0)),
    ]);
    let mut out = Vec::new();
    write_amf0_value(&Amf0Value::String("@setDataFrame".to_string()), &mut out);
    write_amf0_value(&Amf0Value::String("onMetaData".to_string()), &mut out);
    write_amf0_value(&metadata, &mut out);
    out
}

fn build_avc_video_tag(pkt: &EncodedVideoPacket, avcc: &[u8]) -> Vec<u8> {
    let cts =
        (pkt.pts_100ns.saturating_sub(pkt.dts_100ns).max(0) / 10_000).clamp(0, 0xff_ffff) as u32;
    let mut out = vec![if pkt.is_keyframe { 0x17 } else { 0x27 }, 0x01];
    out.extend_from_slice(&cts.to_be_bytes()[1..]);
    out.extend_from_slice(avcc);
    out
}

fn build_aac_audio_tag(sequence_header: bool, data: &[u8]) -> Vec<u8> {
    let mut out = vec![0xaf, if sequence_header { 0x00 } else { 0x01 }];
    out.extend_from_slice(data);
    out
}

fn write_message_to_socket(
    socket: &Arc<Mutex<TcpStream>>,
    chunk_stream_id: u32,
    message_type: u8,
    stream_id: u32,
    timestamp: u32,
    payload: &[u8],
) -> Result<(), String> {
    let encoded = encode_rtmp_message(
        chunk_stream_id,
        message_type,
        stream_id,
        timestamp,
        payload,
        OUT_CHUNK_SIZE,
    );
    let mut socket = socket
        .lock()
        .map_err(|_| "RTMP socket mutex is poisoned".to_string())?;
    socket
        .write_all(&encoded)
        .map_err(|err| format!("RTMP write failed: {err}"))
}

fn handle_inbound_message(
    message: &RtmpMessage,
    reader: &mut ChunkReader,
    socket: &Arc<Mutex<TcpStream>>,
) -> Result<(), String> {
    match message.message_type {
        CONTROL_SET_CHUNK_SIZE if message.payload.len() >= 4 => {
            let size = u32::from_be_bytes(message.payload[..4].try_into().unwrap()) as usize;
            reader.in_chunk_size = size.clamp(1, 65_536);
        }
        CONTROL_ABORT_MESSAGE => {}
        CONTROL_WINDOW_ACK_SIZE | CONTROL_SET_PEER_BANDWIDTH => {}
        CONTROL_USER_CONTROL => {
            if message.payload.len() >= 2 {
                let event = u16::from_be_bytes(message.payload[..2].try_into().unwrap());
                if event == 3 && message.payload.len() >= 6 {
                    let mut response = Vec::with_capacity(6);
                    response.extend_from_slice(&6u16.to_be_bytes());
                    response.extend_from_slice(&message.payload[2..6]);
                    write_message_to_socket(socket, 2, CONTROL_USER_CONTROL, 0, 0, &response)?;
                }
            }
        }
        MESSAGE_COMMAND_AMF0 | MESSAGE_COMMAND_AMF3 => {
            let payload =
                if message.message_type == MESSAGE_COMMAND_AMF3 && !message.payload.is_empty() {
                    &message.payload[1..]
                } else {
                    &message.payload[..]
                };
            let values = Amf0Parser::new(payload)
                .all_values()
                .map_err(|err| format!("failed to parse inbound RTMP command: {err}"))?;
            if let Some(err) = control_plane_failure(&values) {
                return Err(err);
            }
        }
        _ => {}
    }
    Ok(())
}

fn store_inbound_error(slot: &Arc<Mutex<Option<String>>>, err: String) {
    if let Ok(mut slot) = slot.lock()
        && slot.is_none()
    {
        *slot = Some(err);
    }
}

fn inbound_pump_loop(
    mut read_socket: TcpStream,
    write_socket: Arc<Mutex<TcpStream>>,
    stop: Arc<AtomicBool>,
    error_slot: Arc<Mutex<Option<String>>>,
    initial_reader: ChunkReader,
) {
    let mut reader = initial_reader;
    while !stop.load(Ordering::Relaxed) {
        match reader.read_message(&mut read_socket) {
            Ok(Some(message)) => {
                if let Err(err) = handle_inbound_message(&message, &mut reader, &write_socket) {
                    store_inbound_error(&error_slot, err);
                    break;
                }
            }
            Ok(None) => {}
            Err(err) => {
                if !stop.load(Ordering::Relaxed) {
                    store_inbound_error(&error_slot, format!("RTMP control channel failed: {err}"));
                }
                break;
            }
        }
    }
}

// Inbound control servicing is deliberately bounded: one polling reader thread
// owns a cloned read handle, complete RTMP messages are capped by the protocol's
// 24-bit length (16 MiB), and only control/command messages are interpreted.
// Short read timeouts let the thread observe shutdown without corrupting
// partially-read chunk state. Window-size acknowledgements are still not
// generated; pings, chunk-size changes, _error and error onStatus messages are
// handled.
struct InboundPump {
    stop: Arc<AtomicBool>,
    error: Arc<Mutex<Option<String>>>,
    thread: Option<JoinHandle<()>>,
}

fn spawn_inbound_pump(
    socket: &Arc<Mutex<TcpStream>>,
    initial_reader: ChunkReader,
) -> Result<InboundPump, String> {
    let read_socket = {
        let socket = socket
            .lock()
            .map_err(|_| "RTMP socket mutex is poisoned".to_string())?;
        socket
            .try_clone()
            .map_err(|err| format!("failed to clone RTMP socket for control reads: {err}"))?
    };
    read_socket
        .set_read_timeout(Some(CONTROL_READ_POLL_INTERVAL))
        .map_err(|err| format!("failed to configure RTMP control reader polling: {err}"))?;

    let stop = Arc::new(AtomicBool::new(false));
    let error = Arc::new(Mutex::new(None));
    let thread_stop = Arc::clone(&stop);
    let thread_error = Arc::clone(&error);
    let thread_write_socket = Arc::clone(socket);
    let thread = thread::Builder::new()
        .name("gsr-win-rtmp-control".to_owned())
        .spawn(move || {
            inbound_pump_loop(
                read_socket,
                thread_write_socket,
                thread_stop,
                thread_error,
                initial_reader,
            );
        })
        .map_err(|err| format!("failed to spawn RTMP control reader: {err}"))?;
    Ok(InboundPump {
        stop,
        error,
        thread: Some(thread),
    })
}

pub struct RtmpPublisher {
    socket: Arc<Mutex<TcpStream>>,
    reader: ChunkReader,
    inbound: Option<InboundPump>,
    stream_id: u32,
    avc_config: Option<Vec<u8>>,
    audio_specific_config: Vec<u8>,
    video_sequence_sent: bool,
    audio_sequence_sent: bool,
}

impl RtmpPublisher {
    pub fn connect(url: &str, config: &StreamConfig) -> Result<Self, String> {
        if config.video_codec != EncodedVideoCodec::H264 {
            return Err("RTMP publishing currently supports only H.264 video".to_string());
        }
        let parsed = parse_rtmp_url(url)?;
        let address = if parsed.host.contains(':') {
            format!("[{}]:{}", parsed.host, parsed.port)
        } else {
            format!("{}:{}", parsed.host, parsed.port)
        };
        let addrs = address
            .to_socket_addrs()
            .map_err(|err| format!("failed to resolve RTMP host {address}: {err}"))?;
        let mut socket = None;
        let mut last_error = None;
        for socket_addr in addrs {
            match TcpStream::connect_timeout(&socket_addr, Duration::from_secs(5)) {
                Ok(stream) => {
                    socket = Some(stream);
                    break;
                }
                Err(err) => last_error = Some(err),
            }
        }
        let mut socket = socket.ok_or_else(|| match last_error {
            Some(err) => format!("failed to connect to RTMP server {address}: {err}"),
            None => format!("failed to resolve RTMP host {address}"),
        })?;
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .map_err(|err| format!("failed to set RTMP read timeout: {err}"))?;
        socket
            .set_write_timeout(Some(Duration::from_secs(5)))
            .map_err(|err| format!("failed to set RTMP write timeout: {err}"))?;
        socket.set_nodelay(true).ok();

        let mut c0c1 = Vec::with_capacity(1 + RTMP_HANDSHAKE_SIZE);
        c0c1.push(RTMP_VERSION);
        let mut c1 = Vec::with_capacity(RTMP_HANDSHAKE_SIZE);
        c1.extend_from_slice(&0u32.to_be_bytes());
        c1.extend_from_slice(&0u32.to_be_bytes());
        c1.extend_from_slice(&random_bytes(RTMP_HANDSHAKE_SIZE - 8));
        c0c1.extend_from_slice(&c1);
        socket
            .write_all(&c0c1)
            .map_err(|err| format!("RTMP handshake write failed: {err}"))?;
        let mut s0s1s2 = vec![0u8; 1 + RTMP_HANDSHAKE_SIZE * 2];
        socket
            .read_exact(&mut s0s1s2)
            .map_err(|err| format!("RTMP handshake read failed: {err}"))?;
        if s0s1s2[0] != RTMP_VERSION {
            return Err(format!(
                "RTMP server requested unsupported version 0x{:02x}",
                s0s1s2[0]
            ));
        }
        let mut c2 = Vec::with_capacity(RTMP_HANDSHAKE_SIZE);
        c2.extend_from_slice(&s0s1s2[1..1 + RTMP_HANDSHAKE_SIZE]);
        socket
            .write_all(&c2)
            .map_err(|err| format!("RTMP handshake response failed: {err}"))?;
        socket
            .set_read_timeout(Some(CONTROL_READ_POLL_INTERVAL))
            .map_err(|err| format!("failed to configure RTMP command read polling: {err}"))?;

        let (sps, pps) = extract_h264_sps_pps(&config.video_sequence_header);
        let avc_config = match (sps, pps) {
            (Some(sps), Some(pps)) => Some(build_avcc_config(&sps, &pps)),
            _ => None,
        };
        let mut publisher = Self {
            socket: Arc::new(Mutex::new(socket)),
            reader: ChunkReader::new(),
            inbound: None,
            stream_id: 1,
            avc_config,
            audio_specific_config: if config.audio_specific_config.len() >= 2 {
                config.audio_specific_config[..2].to_vec()
            } else {
                AAC_LC_48KHZ_STEREO_ASC.to_vec()
            },
            video_sequence_sent: false,
            audio_sequence_sent: false,
        };

        publisher.send_control(
            CONTROL_SET_CHUNK_SIZE,
            2,
            0,
            0,
            &(OUT_CHUNK_SIZE as u32).to_be_bytes(),
        )?;
        publisher.perform_connect(&parsed)?;
        let startup_reader = std::mem::replace(&mut publisher.reader, ChunkReader::new());
        publisher.inbound = Some(spawn_inbound_pump(&publisher.socket, startup_reader)?);
        publisher.send_metadata(config)?;
        Ok(publisher)
    }

    fn tc_url(parsed: &RtmpUrl) -> String {
        if parsed.port == 1935 {
            format!("rtmp://{}/{}", parsed.host, parsed.app)
        } else {
            format!("rtmp://{}:{}/{}", parsed.host, parsed.port, parsed.app)
        }
    }

    fn write_message(
        &mut self,
        chunk_stream_id: u32,
        message_type: u8,
        stream_id: u32,
        timestamp: u32,
        payload: &[u8],
    ) -> Result<(), String> {
        write_message_to_socket(
            &self.socket,
            chunk_stream_id,
            message_type,
            stream_id,
            timestamp,
            payload,
        )
    }

    fn send_control(
        &mut self,
        message_type: u8,
        chunk_stream_id: u32,
        stream_id: u32,
        timestamp: u32,
        payload: &[u8],
    ) -> Result<(), String> {
        self.write_message(chunk_stream_id, message_type, stream_id, timestamp, payload)
    }

    fn send_command(
        &mut self,
        stream_id: u32,
        name: &str,
        transaction_id: f64,
        values: &[Amf0Value],
    ) -> Result<(), String> {
        let payload = encode_amf0_command(name, transaction_id, values);
        self.write_message(3, MESSAGE_COMMAND_AMF0, stream_id, 0, &payload)
    }

    fn read_command(&mut self) -> Result<Option<Vec<Amf0Value>>, String> {
        loop {
            let Some(message) = ({
                let mut socket = self
                    .socket
                    .lock()
                    .map_err(|_| "RTMP socket mutex is poisoned".to_string())?;
                self.reader.read_message(&mut socket)?
            }) else {
                return Ok(None);
            };
            match message.message_type {
                CONTROL_SET_CHUNK_SIZE if message.payload.len() >= 4 => {
                    let size =
                        u32::from_be_bytes(message.payload[..4].try_into().unwrap()) as usize;
                    self.reader.in_chunk_size = size.clamp(1, 65_536);
                }
                CONTROL_ABORT_MESSAGE => {}
                CONTROL_WINDOW_ACK_SIZE | CONTROL_SET_PEER_BANDWIDTH => {}
                CONTROL_USER_CONTROL => self.handle_user_control(&message)?,
                MESSAGE_COMMAND_AMF0 | MESSAGE_COMMAND_AMF3 => {
                    let payload = if message.message_type == MESSAGE_COMMAND_AMF3
                        && !message.payload.is_empty()
                    {
                        &message.payload[1..]
                    } else {
                        &message.payload[..]
                    };
                    return Amf0Parser::new(payload).all_values().map(Some);
                }
                _ => {}
            }
        }
    }

    fn handle_user_control(&mut self, message: &RtmpMessage) -> Result<(), String> {
        if message.payload.len() >= 2 {
            let event = u16::from_be_bytes(message.payload[..2].try_into().unwrap());
            if event == 3 && message.payload.len() >= 6 {
                let mut response = Vec::with_capacity(6);
                response.extend_from_slice(&6u16.to_be_bytes());
                response.extend_from_slice(&message.payload[2..6]);
                self.write_message(2, CONTROL_USER_CONTROL, 0, 0, &response)?;
            }
        }
        Ok(())
    }

    fn wait_for_transaction(&mut self, wanted: f64) -> Result<Vec<Amf0Value>, String> {
        let deadline = std::time::Instant::now() + Duration::from_secs(6);
        while std::time::Instant::now() < deadline {
            let Some(values) = self.read_command()? else {
                continue;
            };
            let name = values.first().and_then(|value| match value {
                Amf0Value::String(name) => Some(name.as_str()),
                _ => None,
            });
            let transaction = values.get(1).and_then(|value| match value {
                Amf0Value::Number(number) => Some(*number),
                _ => None,
            });
            if transaction == Some(wanted) {
                if name == Some("_error") {
                    return Err(format!("RTMP command {wanted} returned _error: {values:?}"));
                }
                if name == Some("_result")
                    || name == Some("onFCPublish")
                    || name == Some("onStatus")
                {
                    return Ok(values);
                }
            }
        }
        Err(format!("timed out waiting for RTMP transaction {wanted}"))
    }

    fn perform_connect(&mut self, parsed: &RtmpUrl) -> Result<(), String> {
        let tc_url = Self::tc_url(parsed);
        let connect_object = object_value(vec![
            ("app", Amf0Value::String(parsed.app.clone())),
            ("tcUrl", Amf0Value::String(tc_url)),
            ("fpad", Amf0Value::Bool(false)),
            ("capabilities", Amf0Value::Number(15.0)),
            ("audioCodecs", Amf0Value::Number(3191.0)),
            ("videoCodecs", Amf0Value::Number(252.0)),
            ("videoFunction", Amf0Value::Number(1.0)),
            ("flashVer", Amf0Value::String("FMLE/3.0".to_string())),
        ]);
        self.send_command(0, "connect", 1.0, &[connect_object])?;
        self.wait_for_transaction(1.0)?;

        self.send_command(
            0,
            "releaseStream",
            2.0,
            &[
                Amf0Value::Null,
                Amf0Value::String(parsed.stream_key.clone()),
            ],
        )?;
        self.send_command(
            0,
            "FCPublish",
            3.0,
            &[
                Amf0Value::Null,
                Amf0Value::String(parsed.stream_key.clone()),
            ],
        )?;
        self.send_command(0, "createStream", 4.0, &[Amf0Value::Null])?;
        let values = self.wait_for_transaction(4.0)?;
        if let Some(Amf0Value::Number(stream_id)) = values.get(3) {
            self.stream_id = *stream_id as u32;
        }
        self.send_command(
            self.stream_id,
            "publish",
            0.0,
            &[
                Amf0Value::Null,
                Amf0Value::String(parsed.stream_key.clone()),
                Amf0Value::String("live".to_string()),
            ],
        )?;
        self.wait_for_publish_status()
    }

    fn wait_for_publish_status(&mut self) -> Result<(), String> {
        let deadline = std::time::Instant::now() + Duration::from_secs(6);
        while std::time::Instant::now() < deadline {
            let Some(values) = self.read_command()? else {
                continue;
            };
            match classify_publish_status(&values) {
                PublishStatus::Started => return Ok(()),
                PublishStatus::Rejected(err) => return Err(err),
                PublishStatus::NotPublish => {}
            }
        }
        Err("timed out waiting for RTMP NetStream.Publish.Start acknowledgement".to_string())
    }

    fn send_metadata(&mut self, config: &StreamConfig) -> Result<(), String> {
        let metadata = build_metadata(config);
        self.write_message(3, MESSAGE_DATA_AMF0, self.stream_id, 0, &metadata)
    }

    fn check_inbound_error(&self) -> Result<(), String> {
        let Some(inbound) = &self.inbound else {
            return Ok(());
        };
        let error = inbound
            .error
            .lock()
            .map_err(|_| "RTMP control error mutex is poisoned".to_string())?
            .clone();
        match error {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    fn stop_inbound(&mut self) {
        let Some(mut inbound) = self.inbound.take() else {
            return;
        };
        inbound.stop.store(true, Ordering::Relaxed);
        if let Ok(socket) = self.socket.lock() {
            let _ = socket.shutdown(Shutdown::Read);
        }
        if let Some(thread) = inbound.thread.take() {
            let _ = thread.join();
        }
    }

    fn ensure_video_sequence_header(&mut self, pkt: &EncodedVideoPacket) -> Result<(), String> {
        if self.video_sequence_sent {
            return Ok(());
        }
        if self.avc_config.is_none()
            && pkt.is_keyframe
            && let (Some(sps), Some(pps)) = extract_h264_sps_pps(&pkt.data)
        {
            self.avc_config = Some(build_avcc_config(&sps, &pps));
        }
        let Some(avc_config) = self.avc_config.clone() else {
            return Err(
                "cannot publish RTMP video before an H.264 sequence header is available"
                    .to_string(),
            );
        };
        let mut payload = vec![0x17, 0x00, 0, 0, 0];
        payload.extend_from_slice(&avc_config);
        self.write_message(
            4,
            MESSAGE_VIDEO,
            self.stream_id,
            (pkt.dts_100ns.max(0) / 10_000) as u32,
            &payload,
        )?;
        self.video_sequence_sent = true;
        Ok(())
    }

    pub fn send_video(&mut self, pkt: &EncodedVideoPacket) -> Result<(), String> {
        self.check_inbound_error()?;
        self.ensure_video_sequence_header(pkt)?;
        let avcc = annexb_to_avcc(&pkt.data);
        if avcc.is_empty() {
            return Ok(());
        }
        let tag = build_avc_video_tag(pkt, &avcc);
        self.write_message(
            4,
            MESSAGE_VIDEO,
            self.stream_id,
            (pkt.dts_100ns.max(0) / 10_000) as u32,
            &tag,
        )
    }

    pub fn send_audio(&mut self, pkt: &EncodedAudioPacket) -> Result<(), String> {
        self.check_inbound_error()?;
        if pkt.track_index != 0 {
            return Ok(());
        }
        let timestamp = (pkt.pts_100ns.max(0) / 10_000) as u32;
        if !self.audio_sequence_sent {
            let tag = build_aac_audio_tag(true, &self.audio_specific_config);
            self.write_message(5, MESSAGE_AUDIO, self.stream_id, timestamp, &tag)?;
            self.audio_sequence_sent = true;
        }
        let tag = build_aac_audio_tag(false, &pkt.data);
        self.write_message(5, MESSAGE_AUDIO, self.stream_id, timestamp, &tag)
    }

    pub fn finish(mut self) {
        let _ = self.send_command(self.stream_id, "FCUnpublish", 5.0, &[Amf0Value::Null]);
        let _ = self.send_command(
            self.stream_id,
            "deleteStream",
            6.0,
            &[Amf0Value::Null, Amf0Value::Number(self.stream_id as f64)],
        );
        self.stop_inbound();
    }
}

impl Drop for RtmpPublisher {
    fn drop(&mut self) {
        self.stop_inbound();
    }
}

#[cfg(test)]
mod tests {
    use super::super::types::HNS_PER_SEC;
    use super::*;

    #[test]
    fn parses_common_rtmp_urls() {
        let twitch = parse_rtmp_url("rtmp://live.twitch.tv/app/live_12345").unwrap();
        assert_eq!(twitch.host, "live.twitch.tv");
        assert_eq!(twitch.port, 1935);
        assert_eq!(twitch.app, "app");
        assert_eq!(twitch.stream_key, "live_12345");

        let youtube = parse_rtmp_url("rtmp://a.rtmp.youtube.com/live2/abcd-efgh").unwrap();
        assert_eq!(youtube.app, "live2");
        assert_eq!(youtube.stream_key, "abcd-efgh");

        let custom = parse_rtmp_url("rtmp://example.com:1936/myapp/mykey").unwrap();
        assert_eq!(custom.host, "example.com");
        assert_eq!(custom.port, 1936);
        assert_eq!(custom.app, "myapp");
        assert_eq!(custom.stream_key, "mykey");
    }

    #[test]
    fn rejects_invalid_rtmp_urls() {
        assert!(parse_rtmp_url("http://example.com/app/key").is_err());
        assert!(parse_rtmp_url("rtmp://example.com").is_err());
        assert!(parse_rtmp_url("rtmp://example.com/app").is_err());
    }

    fn status_command(code: &str, level: &str) -> Vec<Amf0Value> {
        vec![
            Amf0Value::String("onStatus".to_owned()),
            Amf0Value::Number(0.0),
            Amf0Value::Null,
            object_value(vec![
                ("code", Amf0Value::String(code.to_owned())),
                ("level", Amf0Value::String(level.to_owned())),
            ]),
        ]
    }

    #[test]
    fn publish_status_classification_accepts_start_and_rejects_denial() {
        assert_eq!(
            classify_publish_status(&status_command("NetStream.Publish.Start", "status")),
            PublishStatus::Started
        );
        for code in [
            "NetStream.Publish.Denied",
            "NetStream.Publish.BadName",
            "NetStream.Publish.AlreadyPublishing",
        ] {
            assert!(
                matches!(
                    classify_publish_status(&status_command(code, "status")),
                    PublishStatus::Rejected(_)
                ),
                "{code}"
            );
        }
        assert!(matches!(
            classify_publish_status(&status_command("NetStream.Publish.Start", "error")),
            PublishStatus::Rejected(_)
        ));
        assert_eq!(
            classify_publish_status(&status_command("NetStream.Unpublish.Success", "status")),
            PublishStatus::NotPublish
        );
    }

    #[test]
    fn control_plane_failure_detects_error_commands_but_not_normal_status() {
        let error = vec![
            Amf0Value::String("_error".to_owned()),
            Amf0Value::Number(0.0),
            Amf0Value::Null,
            object_value(vec![(
                "description",
                Amf0Value::String("denied".to_owned()),
            )]),
        ];
        assert!(control_plane_failure(&error).is_some());
        assert!(
            control_plane_failure(&status_command("NetStream.Unpublish.Success", "status"))
                .is_none()
        );
    }

    #[test]
    fn amf0_encoding_is_binary_correct() {
        let encoded = encode_amf0_command(
            "connect",
            1.0,
            &[object_value(vec![
                ("app", Amf0Value::String("live".to_string())),
                ("fpad", Amf0Value::Bool(false)),
            ])],
        );
        assert_eq!(&encoded[..4], &[0x02, 0x00, 0x07, b'c']);
        assert!(encoded.windows(7).any(|window| window == b"connect"));
        assert_eq!(encoded[10], 0x00);
        assert!(encoded.windows(3).any(|window| window == b"app"));
        assert!(encoded.ends_with(&[0, 0, 0x09]));
    }

    fn loopback_pair() -> (TcpStream, TcpStream) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (server, _) = listener.accept().unwrap();
        client
            .set_read_timeout(Some(Duration::from_millis(25)))
            .unwrap();
        (client, server)
    }

    fn push_u24(out: &mut Vec<u8>, value: u32) {
        out.extend_from_slice(&value.to_be_bytes()[1..]);
    }

    #[test]
    fn chunk_reader_preserves_partial_header_across_timeouts() {
        let (mut read_socket, mut write_socket) = loopback_pair();
        let payload = b"publish-ok";
        let encoded = encode_rtmp_message(3, MESSAGE_COMMAND_AMF0, 1, 0x010203, payload, 128);
        let split = 7;
        write_socket.write_all(&encoded[..split]).unwrap();

        let mut reader = ChunkReader::new();
        assert!(reader.read_message(&mut read_socket).unwrap().is_none());
        assert!(reader.read_message(&mut read_socket).unwrap().is_none());

        write_socket.write_all(&encoded[split..]).unwrap();
        let message = reader
            .read_message(&mut read_socket)
            .unwrap()
            .expect("complete message after the timeout");
        assert_eq!(message.message_type, MESSAGE_COMMAND_AMF0);
        assert_eq!(message._stream_id, 1);
        assert_eq!(message._timestamp, 0x010203);
        assert_eq!(message.payload, payload);
    }

    #[test]
    fn chunk_reader_preserves_split_chunk_payloads_across_timeouts() {
        let (mut read_socket, mut write_socket) = loopback_pair();
        let payload: Vec<u8> = (0u8..10).collect();
        let encoded = encode_rtmp_message(4, MESSAGE_VIDEO, 1, 99, &payload, 4);
        assert_eq!(encoded.len(), 24);
        let mut reader = ChunkReader::new();
        reader.in_chunk_size = 4;

        write_socket.write_all(&encoded[..14]).unwrap();
        assert!(reader.read_message(&mut read_socket).unwrap().is_none());
        assert!(reader.read_message(&mut read_socket).unwrap().is_none());

        write_socket.write_all(&encoded[14..17]).unwrap();
        assert!(reader.read_message(&mut read_socket).unwrap().is_none());
        assert!(reader.read_message(&mut read_socket).unwrap().is_none());

        write_socket.write_all(&encoded[17..]).unwrap();
        let message = reader
            .read_message(&mut read_socket)
            .unwrap()
            .expect("multi-chunk message after timeouts");
        assert_eq!(message.message_type, MESSAGE_VIDEO);
        assert_eq!(message.payload, payload);
    }

    #[test]
    fn chunk_reader_preserves_partial_extended_timestamp_across_timeouts() {
        let (mut read_socket, mut write_socket) = loopback_pair();
        let payload: Vec<u8> = (0u8..10).collect();
        let timestamp = 0x0100_0000;
        let encoded = encode_rtmp_message(3, MESSAGE_COMMAND_AMF0, 1, timestamp, &payload, 4);
        let split = 14;
        write_socket.write_all(&encoded[..split]).unwrap();

        let mut reader = ChunkReader::new();
        reader.in_chunk_size = 4;
        assert!(reader.read_message(&mut read_socket).unwrap().is_none());
        assert!(reader.read_message(&mut read_socket).unwrap().is_none());

        write_socket.write_all(&encoded[split..]).unwrap();
        let message = reader
            .read_message(&mut read_socket)
            .unwrap()
            .expect("message with extended timestamp");
        assert_eq!(message._timestamp, timestamp);
        assert_eq!(message.payload, payload);
    }

    #[test]
    fn chunk_reader_handles_fmt1_fmt2_fmt3_and_extended_deltas() {
        let (mut read_socket, mut write_socket) = loopback_pair();
        let mut encoded = Vec::new();

        encoded.push(4);
        push_u24(&mut encoded, 100);
        push_u24(&mut encoded, 1);
        encoded.push(MESSAGE_VIDEO);
        encoded.extend_from_slice(&1u32.to_le_bytes());
        encoded.extend_from_slice(b"a");

        encoded.push((1 << 6) | 4);
        push_u24(&mut encoded, 0xff_ff_ff);
        push_u24(&mut encoded, 1);
        encoded.push(MESSAGE_VIDEO);
        encoded.extend_from_slice(&300u32.to_be_bytes());
        encoded.extend_from_slice(b"b");

        encoded.push((3 << 6) | 4);
        encoded.extend_from_slice(&300u32.to_be_bytes());
        encoded.extend_from_slice(b"c");

        encoded.push((2 << 6) | 4);
        push_u24(&mut encoded, 20);
        encoded.extend_from_slice(b"d");

        encoded.push((3 << 6) | 4);
        encoded.extend_from_slice(b"e");

        write_socket.write_all(&encoded).unwrap();
        let mut reader = ChunkReader::new();
        for (payload, timestamp) in [
            (b"a", 100),
            (b"b", 400),
            (b"c", 700),
            (b"d", 720),
            (b"e", 740),
        ] {
            let message = reader
                .read_message(&mut read_socket)
                .unwrap()
                .expect("message in fmt sequence");
            assert_eq!(message.payload, payload);
            assert_eq!(message._timestamp, timestamp);
        }
    }

    #[test]
    fn chunk_reader_rejects_interleaved_message_restart() {
        let (mut read_socket, mut write_socket) = loopback_pair();
        let mut encoded = Vec::new();
        encoded.push(4);
        push_u24(&mut encoded, 0);
        push_u24(&mut encoded, 300);
        encoded.push(MESSAGE_VIDEO);
        encoded.extend_from_slice(&1u32.to_le_bytes());
        encoded.extend_from_slice(&[7u8; 128]);
        encoded.push((1 << 6) | 4);
        push_u24(&mut encoded, 1);
        push_u24(&mut encoded, 1);
        encoded.push(MESSAGE_VIDEO);
        encoded.extend_from_slice(b"x");

        write_socket.write_all(&encoded).unwrap();
        let mut reader = ChunkReader::new();
        let err = reader
            .read_message(&mut read_socket)
            .expect_err("restarting a chunk stream mid-message must be rejected");
        assert!(err.contains("interleaved"));
    }

    #[test]
    fn chunk_reader_allows_interleaving_other_chunk_streams() {
        let (mut read_socket, mut write_socket) = loopback_pair();
        let payload_a: Vec<u8> = (0u8..10).collect();
        let payload_b = b"cmd";
        let mut encoded = Vec::new();

        encoded.push(4);
        push_u24(&mut encoded, 0);
        push_u24(&mut encoded, payload_a.len() as u32);
        encoded.push(MESSAGE_VIDEO);
        encoded.extend_from_slice(&1u32.to_le_bytes());
        encoded.extend_from_slice(&payload_a[..4]);

        encoded.push(6);
        push_u24(&mut encoded, 0);
        push_u24(&mut encoded, payload_b.len() as u32);
        encoded.push(MESSAGE_COMMAND_AMF0);
        encoded.extend_from_slice(&0u32.to_le_bytes());
        encoded.extend_from_slice(payload_b);

        encoded.push((3 << 6) | 4);
        encoded.extend_from_slice(&payload_a[4..8]);
        encoded.push((3 << 6) | 4);
        encoded.extend_from_slice(&payload_a[8..]);

        write_socket.write_all(&encoded).unwrap();
        let mut reader = ChunkReader::new();
        reader.in_chunk_size = 4;
        let first = reader
            .read_message(&mut read_socket)
            .unwrap()
            .expect("interleaved complete message");
        assert_eq!(first.message_type, MESSAGE_COMMAND_AMF0);
        assert_eq!(first.payload, payload_b);
        let second = reader
            .read_message(&mut read_socket)
            .unwrap()
            .expect("continued video message");
        assert_eq!(second.message_type, MESSAGE_VIDEO);
        assert_eq!(second.payload, payload_a);
    }

    #[test]
    fn chunk_reader_applies_chunk_size_changes_to_following_chunks() {
        let (mut read_socket, mut write_socket) = loopback_pair();
        let payload: Vec<u8> = (0u8..10).collect();
        let mut encoded =
            encode_rtmp_message(2, CONTROL_SET_CHUNK_SIZE, 0, 0, &4u32.to_be_bytes(), 128);
        encoded.extend_from_slice(&encode_rtmp_message(4, MESSAGE_VIDEO, 1, 0, &payload, 4));
        write_socket.write_all(&encoded).unwrap();
        let write_socket = Arc::new(Mutex::new(write_socket));

        let mut reader = ChunkReader::new();
        let control = reader
            .read_message(&mut read_socket)
            .unwrap()
            .expect("set-chunk-size control message");
        handle_inbound_message(&control, &mut reader, &write_socket).unwrap();
        assert_eq!(reader.in_chunk_size, 4);

        let video = reader
            .read_message(&mut read_socket)
            .unwrap()
            .expect("video message chunked with the new size");
        assert_eq!(video.message_type, MESSAGE_VIDEO);
        assert_eq!(video.payload, payload);
    }

    #[test]
    fn inbound_pump_stops_without_inbound_data() {
        let (socket, _peer) = loopback_pair();
        let socket = Arc::new(Mutex::new(socket));
        let mut inbound = spawn_inbound_pump(&socket, ChunkReader::new()).unwrap();
        inbound.stop.store(true, Ordering::Relaxed);
        let join_handle = inbound.thread.take().unwrap();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        thread::spawn(move || {
            let _ = join_handle.join();
            let _ = done_tx.send(());
        });
        assert!(
            done_rx.recv_timeout(Duration::from_secs(2)).is_ok(),
            "inbound control reader did not stop after its stop flag was set"
        );
    }

    #[test]
    fn rtmp_chunk_framing_splits_payloads() {
        let payload = vec![7u8; 10];
        let encoded = encode_rtmp_message(4, 9, 1, 0x010203, &payload, 4);
        assert_eq!(encoded[0], 4);
        assert_eq!(&encoded[1..4], &[0x01, 0x02, 0x03]);
        assert_eq!(&encoded[4..7], &[0, 0, 10]);
        assert_eq!(encoded[7], 9);
        assert_eq!(&encoded[8..12], &1u32.to_le_bytes());
        assert_eq!(&encoded[12..16], &[7, 7, 7, 7]);
        assert_eq!(encoded[16], 0xc4);
        assert_eq!(&encoded[17..21], &[7, 7, 7, 7]);
        assert_eq!(encoded[21], 0xc4);
        assert_eq!(&encoded[22..24], &[7, 7]);
    }

    #[test]
    fn avc_and_aac_tags_are_built_correctly() {
        let pkt = EncodedVideoPacket {
            codec: EncodedVideoCodec::H264,
            pts_100ns: HNS_PER_SEC + 20_000,
            dts_100ns: HNS_PER_SEC,
            duration_100ns: HNS_PER_SEC / 60,
            is_keyframe: true,
            data: Vec::new(),
        };
        let video = build_avc_video_tag(&pkt, &[1, 2, 3]);
        assert_eq!(&video[..5], &[0x17, 0x01, 0, 0, 2]);
        assert_eq!(&video[5..], &[1, 2, 3]);
        assert_eq!(
            build_aac_audio_tag(true, &[0x11, 0x90]),
            vec![0xaf, 0, 0x11, 0x90]
        );
        assert_eq!(build_aac_audio_tag(false, &[1, 2]), vec![0xaf, 1, 1, 2]);
    }
}
