use super::*;

const MAX_FUTURE_JOBS: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveJob {
    pub job: NewExtendedMiningJob,
    pub prevhash: SetNewPrevHash,
    pub ntime: u32,
    pub clean_jobs: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChannelUpdate {
    NewJob(ActiveJob),
    TargetChanged(Target),
    ExtranoncePrefixChanged(Vec<u8>),
    Reconnect(Reconnect),
    Closed(CloseChannel),
    Disconnected,
}

#[derive(Debug)]
pub struct ChannelTracker {
    channel_id: u32,
    group_channel_id: u32,
    target: Target,
    extranonce_prefix: Vec<u8>,
    extranonce_size: usize,
    latest_prevhash: Option<SetNewPrevHash>,
    pending_prevhash: Option<SetNewPrevHash>,
    future_jobs: VecDeque<(u32, NewExtendedMiningJob)>,
}

impl ChannelTracker {
    pub fn new(channel: &OpenExtendedMiningChannelSuccess) -> Self {
        Self {
            channel_id: channel.channel_id,
            group_channel_id: channel.group_channel_id,
            target: channel.target.to_target(),
            extranonce_prefix: channel.extranonce_prefix.clone(),
            extranonce_size: usize::from(channel.extranonce_size),
            latest_prevhash: None,
            pending_prevhash: None,
            future_jobs: VecDeque::new(),
        }
    }

    pub fn channel_id(&self) -> u32 {
        self.channel_id
    }

    pub fn group_channel_id(&self) -> u32 {
        self.group_channel_id
    }

    pub fn target(&self) -> Target {
        self.target
    }

    pub fn extranonce_prefix(&self) -> &[u8] {
        &self.extranonce_prefix
    }

    pub fn extranonce_size(&self) -> usize {
        self.extranonce_size
    }

    fn matches(&self, id: u32) -> bool {
        id == self.channel_id || id == self.group_channel_id
    }

    fn push_future_job(&mut self, job: NewExtendedMiningJob) {
        let id = job.job_id;
        if let Some(pos) = self.future_jobs.iter().position(|(k, _)| *k == id) {
            self.future_jobs.remove(pos);
        } else if self.future_jobs.len() >= MAX_FUTURE_JOBS {
            self.future_jobs.pop_front();
        }
        self.future_jobs.push_back((id, job));
    }

    fn take_future_job(&mut self, job_id: u32) -> Option<NewExtendedMiningJob> {
        let pos = self.future_jobs.iter().position(|(k, _)| *k == job_id)?;
        self.future_jobs.remove(pos).map(|(_, job)| job)
    }

    pub fn apply(&mut self, event: Event) -> Option<ChannelUpdate> {
        match event {
            Event::SetGroupChannel(msg) => {
                if msg.channel_ids.contains(&self.channel_id) {
                    self.group_channel_id = msg.group_channel_id;
                }
                None
            }
            Event::SetTarget(msg) if self.matches(msg.channel_id) => {
                let target = msg.target.to_target();
                self.target = target;
                Some(ChannelUpdate::TargetChanged(target))
            }
            Event::SetExtranoncePrefix(msg) if self.matches(msg.channel_id) => {
                if msg.extranonce_prefix.len() + self.extranonce_size > MAX_EXTRANONCE_LEN {
                    warn!(
                        "Ignoring oversized SV2 SetExtranoncePrefix (prefix_len={}, extranonce_size={})",
                        msg.extranonce_prefix.len(),
                        self.extranonce_size
                    );
                    return None;
                }
                self.extranonce_prefix = msg.extranonce_prefix.clone();
                Some(ChannelUpdate::ExtranoncePrefixChanged(
                    msg.extranonce_prefix,
                ))
            }
            Event::NewExtendedMiningJob(job) if self.matches(job.channel_id) => {
                self.handle_job(job)
            }
            Event::SetNewPrevHash(prev) if self.matches(prev.channel_id) => {
                self.latest_prevhash = Some(prev);
                let activated = self.take_future_job(prev.job_id);
                self.future_jobs.clear();
                if let Some(job) = activated {
                    self.pending_prevhash = None;
                    Some(ChannelUpdate::NewJob(ActiveJob {
                        job,
                        prevhash: prev,
                        ntime: prev.ntime_start,
                        clean_jobs: true,
                    }))
                } else {
                    self.pending_prevhash = Some(prev);
                    None
                }
            }
            Event::CloseChannel(close) if self.matches(close.channel_id) => {
                Some(ChannelUpdate::Closed(close))
            }
            Event::Reconnect(reconnect) => Some(ChannelUpdate::Reconnect(reconnect)),
            Event::Disconnected => Some(ChannelUpdate::Disconnected),
            Event::UpdateChannelError(err) => {
                warn!(
                    "SV2 UpdateChannel.Error channel={}: {}",
                    err.channel_id, err.error_code
                );
                None
            }
            Event::ChannelEndpointChanged(msg) => {
                info!("SV2 ChannelEndpointChanged channel={}", msg.channel_id);
                None
            }
            _ => None,
        }
    }

    fn handle_job(&mut self, job: NewExtendedMiningJob) -> Option<ChannelUpdate> {
        if let Some(ntime) = job.ntime_start {
            if let Some(prevhash) = self.latest_prevhash {
                let clean_jobs = self.pending_prevhash.take().is_some();
                return Some(ChannelUpdate::NewJob(ActiveJob {
                    job,
                    prevhash,
                    ntime,
                    clean_jobs,
                }));
            }
            debug!(
                "Ignoring non-future job {} received before SetNewPrevHash",
                job.job_id
            );
            return None;
        }

        if let Some(prevhash) = self.pending_prevhash
            && prevhash.job_id == job.job_id
        {
            self.pending_prevhash = None;
            return Some(ChannelUpdate::NewJob(ActiveJob {
                job,
                prevhash,
                ntime: prevhash.ntime_start,
                clean_jobs: true,
            }));
        }

        self.push_future_job(job);
        None
    }
}

#[cfg(test)]
mod tests {
    use {super::*, pretty_assertions::assert_eq};

    fn tracker() -> ChannelTracker {
        ChannelTracker::new(&OpenExtendedMiningChannelSuccess {
            request_id: 0,
            channel_id: 2,
            target: U256::MAX,
            extranonce_size: 4,
            extranonce_prefix: vec![0xAA, 0xBB],
            group_channel_id: 1,
        })
    }

    fn ext_job(channel_id: u32, job_id: u32, ntime_start: Option<u32>) -> Event {
        Event::NewExtendedMiningJob(NewExtendedMiningJob {
            channel_id,
            job_id,
            ntime_start,
            version: 0x2000_0000,
            version_rolling_allowed: true,
            merkle_path: vec![],
            coinbase_tx_prefix: vec![1],
            coinbase_tx_suffix: vec![2],
        })
    }

    fn prevhash(channel_id: u32, job_id: u32, ntime_start: u32) -> Event {
        Event::SetNewPrevHash(SetNewPrevHash {
            channel_id,
            job_id,
            prev_hash: U256([0x11; 32]),
            ntime_start,
            nbits: 0x1D00_FFFF,
        })
    }

    #[test]
    fn job_activation_order_and_clean_jobs_semantics() {
        let mut t = tracker();

        assert!(t.apply(ext_job(2, 1, Some(100))).is_none());
        assert!(t.apply(ext_job(2, 10, None)).is_none());

        let Some(ChannelUpdate::NewJob(active)) = t.apply(prevhash(1, 10, 200)) else {
            panic!("expected future job activation");
        };
        assert_eq!(
            (active.job.job_id, active.ntime, active.clean_jobs),
            (10, 200, true)
        );

        let Some(ChannelUpdate::NewJob(active)) = t.apply(ext_job(2, 11, Some(210))) else {
            panic!("expected immediate job");
        };
        assert_eq!(
            (active.job.job_id, active.ntime, active.clean_jobs),
            (11, 210, false)
        );

        assert!(t.apply(prevhash(2, 99, 300)).is_none());
        let Some(ChannelUpdate::NewJob(active)) = t.apply(ext_job(2, 100, Some(305))) else {
            panic!("expected non-future job after pending prevhash");
        };
        assert_eq!(
            (active.job.job_id, active.ntime, active.clean_jobs),
            (100, 305, true)
        );
        let Some(ChannelUpdate::NewJob(next)) = t.apply(ext_job(2, 101, Some(310))) else {
            panic!("expected subsequent job");
        };
        assert!(!next.clean_jobs);

        assert!(
            t.apply(Event::SetGroupChannel(SetGroupChannel {
                group_channel_id: 9,
                channel_ids: vec![2, 3],
            }))
            .is_none()
        );
        assert_eq!(t.group_channel_id(), 9);
        assert!(t.apply(prevhash(9, 20, 400)).is_none());
        let Some(ChannelUpdate::NewJob(active)) = t.apply(ext_job(2, 20, None)) else {
            panic!("expected reversed-order job activation");
        };
        assert_eq!((active.job.job_id, active.clean_jobs), (20, true));
    }

    #[test]
    fn filtering_updates_validation_and_future_job_cap() {
        let mut t = tracker();

        assert!(
            t.apply(Event::SetTarget(SetTarget {
                channel_id: 99,
                target: U256::ZERO
            }))
            .is_none()
        );
        assert!(
            t.apply(Event::CloseChannel(CloseChannel {
                channel_id: 99,
                reason_code: "foo".into()
            }))
            .is_none()
        );

        let target = U256([0x10; 32]);
        assert_eq!(
            t.apply(Event::SetTarget(SetTarget {
                channel_id: 2,
                target
            })),
            Some(ChannelUpdate::TargetChanged(target.to_target()))
        );
        assert_eq!(t.target(), target.to_target());

        assert!(
            t.apply(Event::SetExtranoncePrefix(SetExtranoncePrefix {
                channel_id: 2,
                extranonce_prefix: vec![0xFF; 29],
            }))
            .is_none()
        );
        assert_eq!(
            t.apply(Event::SetExtranoncePrefix(SetExtranoncePrefix {
                channel_id: 2,
                extranonce_prefix: vec![0xDE, 0xAD],
            })),
            Some(ChannelUpdate::ExtranoncePrefixChanged(vec![0xDE, 0xAD]))
        );
        assert_eq!(t.extranonce_prefix(), &[0xDE, 0xAD]);

        for id in 100..=(100 + MAX_FUTURE_JOBS as u32 + 5) {
            assert!(t.apply(ext_job(2, id, None)).is_none());
        }
        assert_eq!(t.future_jobs.len(), MAX_FUTURE_JOBS);
        assert!(t.apply(prevhash(2, 100, 200)).is_none());

        let reconnect = Reconnect {
            new_host: "foo".into(),
            new_port: 34254,
        };
        assert_eq!(
            t.apply(Event::Reconnect(reconnect.clone())),
            Some(ChannelUpdate::Reconnect(reconnect))
        );
        let close = CloseChannel {
            channel_id: 2,
            reason_code: "bar".into(),
        };
        assert_eq!(
            t.apply(Event::CloseChannel(close.clone())),
            Some(ChannelUpdate::Closed(close))
        );
        assert_eq!(
            t.apply(Event::Disconnected),
            Some(ChannelUpdate::Disconnected)
        );
    }
}
