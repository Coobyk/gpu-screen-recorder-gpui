use std::collections::VecDeque;
use std::path::Path;

use super::mux::OutputMuxer;
use super::types::{EncodedAudioPacket, EncodedVideoPacket, HNS_PER_SEC, StreamConfig};

const MAX_REPLAY_BYTES: usize = 512 * 1024 * 1024;

pub struct ReplayBuffer {
    replay_secs: u32,
    video: VecDeque<EncodedVideoPacket>,
    audio: VecDeque<EncodedAudioPacket>,
    video_bytes: usize,
    audio_bytes: usize,
    memory_cap: usize,
}

pub struct ReplaySnapshot {
    video: Vec<EncodedVideoPacket>,
    audio: Vec<EncodedAudioPacket>,
}

impl ReplayBuffer {
    pub fn new(replay_secs: u32) -> Self {
        Self {
            replay_secs,
            video: VecDeque::new(),
            audio: VecDeque::new(),
            video_bytes: 0,
            audio_bytes: 0,
            memory_cap: MAX_REPLAY_BYTES,
        }
    }

    #[cfg(test)]
    fn with_memory_cap(replay_secs: u32, memory_cap: usize) -> Self {
        let mut buffer = Self::new(replay_secs);
        buffer.memory_cap = memory_cap;
        buffer
    }

    pub fn push_video(&mut self, pkt: EncodedVideoPacket) {
        self.video_bytes = self.video_bytes.saturating_add(pkt.data.len());
        self.video.push_back(pkt);
        self.trim_video_to_replay_window();
        self.enforce_memory_cap();
        self.trim_audio();
    }

    pub fn push_audio(&mut self, pkt: EncodedAudioPacket) {
        self.audio_bytes = self.audio_bytes.saturating_add(pkt.data.len());
        self.audio.push_back(pkt);
        self.trim_audio();
    }

    fn trim_video_to_replay_window(&mut self) {
        let Some(newest) = self.video.back() else {
            return;
        };
        let newest_pts = newest.pts_100ns;
        let window = self.replay_secs as i64 * HNS_PER_SEC;
        let trim_before = self
            .video
            .iter()
            .enumerate()
            .skip(1)
            .filter(|(_, pkt)| {
                pkt.is_keyframe && newest_pts.saturating_sub(pkt.pts_100ns) >= window
            })
            .map(|(index, _)| index)
            .next_back();
        if let Some(mut count) = trim_before {
            while count > 0 {
                if let Some(pkt) = self.video.pop_front() {
                    self.video_bytes = self.video_bytes.saturating_sub(pkt.data.len());
                }
                count -= 1;
            }
        }
    }

    fn enforce_memory_cap(&mut self) {
        while self.video_bytes.saturating_add(self.audio_bytes) > self.memory_cap {
            let next_keyframe = self
                .video
                .iter()
                .enumerate()
                .skip(1)
                .find(|(_, pkt)| pkt.is_keyframe)
                .map(|(index, _)| index);
            let Some(mut count) = next_keyframe else {
                break;
            };
            if count == 0 {
                break;
            }
            while count > 0 {
                if let Some(pkt) = self.video.pop_front() {
                    self.video_bytes = self.video_bytes.saturating_sub(pkt.data.len());
                }
                count -= 1;
            }
            if self.video.len() <= 1 {
                break;
            }
        }
    }

    fn trim_audio(&mut self) {
        let Some(oldest_video_pts) = self.video.front().map(|pkt| pkt.pts_100ns) else {
            return;
        };
        while self
            .audio
            .front()
            .is_some_and(|pkt| pkt.pts_100ns < oldest_video_pts)
        {
            if let Some(pkt) = self.audio.pop_front() {
                self.audio_bytes = self.audio_bytes.saturating_sub(pkt.data.len());
            }
        }
    }

    pub fn snapshot(&self) -> ReplaySnapshot {
        let Some((key_index, start_pts)) = self
            .video
            .iter()
            .enumerate()
            .find(|(_, pkt)| pkt.is_keyframe)
            .map(|(index, pkt)| (index, pkt.pts_100ns))
        else {
            return ReplaySnapshot {
                video: Vec::new(),
                audio: Vec::new(),
            };
        };

        let video = self
            .video
            .iter()
            .skip(key_index)
            .cloned()
            .map(|mut pkt| {
                pkt.pts_100ns = pkt.pts_100ns.saturating_sub(start_pts).max(0);
                pkt.dts_100ns = pkt.dts_100ns.saturating_sub(start_pts).max(0);
                pkt
            })
            .collect::<Vec<_>>();
        let audio = self
            .audio
            .iter()
            .filter(|pkt| pkt.pts_100ns >= start_pts)
            .cloned()
            .map(|mut pkt| {
                pkt.pts_100ns = pkt.pts_100ns.saturating_sub(start_pts).max(0);
                pkt
            })
            .collect::<Vec<_>>();
        ReplaySnapshot { video, audio }
    }
}

impl ReplaySnapshot {
    pub fn is_empty(&self) -> bool {
        self.video.is_empty()
    }

    #[allow(dead_code)]
    pub fn duration_secs(&self) -> f64 {
        let video_end = self
            .video
            .iter()
            .map(|pkt| pkt.pts_100ns.saturating_add(pkt.duration_100ns))
            .max()
            .unwrap_or(0);
        let audio_end = self
            .audio
            .iter()
            .map(|pkt| pkt.pts_100ns.saturating_add(pkt.duration_100ns))
            .max()
            .unwrap_or(0);
        video_end.max(audio_end) as f64 / HNS_PER_SEC as f64
    }
}

pub fn save_snapshot(
    snapshot: ReplaySnapshot,
    output_path: &Path,
    container: &str,
    config: &StreamConfig,
) -> Result<(), String> {
    if snapshot.is_empty() {
        return Err("replay snapshot is empty".to_string());
    }
    let mut muxer = OutputMuxer::create(output_path, container, config)?;
    let mut video = snapshot.video.into_iter().peekable();
    let mut audio = snapshot.audio.into_iter().peekable();
    loop {
        match (video.peek(), audio.peek()) {
            (Some(video_pkt), Some(audio_pkt)) => {
                if video_pkt.pts_100ns <= audio_pkt.pts_100ns {
                    let pkt = video.next().expect("peeked video packet");
                    muxer.write_video(&pkt)?;
                } else {
                    let pkt = audio.next().expect("peeked audio packet");
                    muxer.write_audio(&pkt)?;
                }
            }
            (Some(_), None) => {
                let pkt = video.next().expect("peeked video packet");
                muxer.write_video(&pkt)?;
            }
            (None, Some(_)) => {
                let pkt = audio.next().expect("peeked audio packet");
                muxer.write_audio(&pkt)?;
            }
            (None, None) => break,
        }
    }
    muxer.finish()
}

#[cfg(test)]
mod tests {
    use super::super::types::EncodedVideoCodec;
    use super::*;

    fn video(pts_secs: i64, keyframe: bool, bytes: usize) -> EncodedVideoPacket {
        EncodedVideoPacket {
            codec: EncodedVideoCodec::H264,
            pts_100ns: pts_secs * HNS_PER_SEC,
            dts_100ns: pts_secs * HNS_PER_SEC,
            duration_100ns: HNS_PER_SEC / 60,
            is_keyframe: keyframe,
            data: vec![1; bytes],
        }
    }

    fn audio(pts_secs: i64, track_index: usize) -> EncodedAudioPacket {
        EncodedAudioPacket {
            track_index,
            pts_100ns: pts_secs * HNS_PER_SEC,
            duration_100ns: HNS_PER_SEC / 50,
            data: vec![2; 16],
        }
    }

    #[test]
    fn trims_only_at_later_gop_boundary() {
        let mut buffer = ReplayBuffer::new(10);
        buffer.push_video(video(0, true, 10));
        for second in 1..=20 {
            buffer.push_video(video(second, second % 5 == 0, 10));
        }
        assert_eq!(buffer.video.front().unwrap().pts_100ns, 10 * HNS_PER_SEC);
        assert!(buffer.video.front().unwrap().is_keyframe);
        assert!(
            buffer
                .video
                .iter()
                .any(|pkt| pkt.pts_100ns == 20 * HNS_PER_SEC)
        );
    }

    #[test]
    fn does_not_trim_without_a_later_keyframe() {
        let mut buffer = ReplayBuffer::new(5);
        buffer.push_video(video(0, true, 10));
        buffer.push_video(video(1, false, 10));
        buffer.push_video(video(8, false, 10));
        assert_eq!(buffer.video.len(), 3);
        assert_eq!(buffer.video.front().unwrap().pts_100ns, 0);
    }

    #[test]
    fn snapshot_rebases_from_oldest_keyframe_and_trims_audio() {
        let mut buffer = ReplayBuffer::new(30);
        buffer.push_video(video(2, false, 10));
        buffer.push_video(video(4, true, 10));
        buffer.push_video(video(5, false, 10));
        buffer.push_audio(audio(3, 0));
        buffer.push_audio(audio(4, 0));
        buffer.push_audio(audio(5, 1));
        let snapshot = buffer.snapshot();
        assert!(!snapshot.is_empty());
        assert_eq!(snapshot.video.len(), 2);
        assert_eq!(snapshot.video[0].pts_100ns, 0);
        assert_eq!(snapshot.video[1].pts_100ns, HNS_PER_SEC);
        assert_eq!(snapshot.audio.len(), 2);
        assert_eq!(snapshot.audio[0].pts_100ns, 0);
        assert!(snapshot.duration_secs() > 1.0);
    }

    #[test]
    fn audio_is_trimmed_to_oldest_retained_video() {
        let mut buffer = ReplayBuffer::new(5);
        buffer.push_audio(audio(0, 0));
        buffer.push_audio(audio(6, 0));
        buffer.push_video(video(0, true, 10));
        buffer.push_video(video(5, true, 10));
        buffer.push_video(video(6, false, 10));
        buffer.push_video(video(10, false, 10));
        assert_eq!(buffer.audio.len(), 1);
        assert_eq!(buffer.audio[0].pts_100ns, 6 * HNS_PER_SEC);
    }

    #[test]
    fn empty_snapshot_is_empty() {
        let buffer = ReplayBuffer::new(10);
        let snapshot = buffer.snapshot();
        assert!(snapshot.is_empty());
        assert_eq!(snapshot.duration_secs(), 0.0);
    }

    #[test]
    fn memory_cap_drops_complete_oldest_gops() {
        let mut buffer = ReplayBuffer::with_memory_cap(1200, 200);
        buffer.push_video(video(0, true, 80));
        buffer.push_video(video(1, false, 80));
        buffer.push_video(video(2, true, 80));
        assert!(buffer.video_bytes + buffer.audio_bytes <= 200);
        assert!(buffer.video.front().unwrap().is_keyframe);
        assert_eq!(buffer.video.front().unwrap().pts_100ns, 2 * HNS_PER_SEC);
    }
}
