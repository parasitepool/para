use {
    super::*,
    controller::{Backend, Controller},
    hasher::{Hasher, HasherError},
    metrics::Metrics,
};

mod controller;
mod hasher;
mod metrics;

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
pub enum Mode {
    Continuous,
    ShareFound,
    BlockFound,
}

#[derive(Debug, Parser)]
pub(crate) struct Miner {
    #[arg(help = "Stratum <HOST:PORT>.")]
    stratum_endpoint: String,
    #[arg(long, help = "Stratum <USERNAME>.")]
    username: Username,
    #[arg(long, help = "Stratum <PASSWORD>.")]
    password: Option<String>,
    #[arg(long, help = "SV2 server <AUTHORITY_PUBKEY> (enables Stratum V2).")]
    authority_pubkey: Option<AuthorityPublicKey>,
    #[arg(
        long,
        value_enum,
        default_value = "continuous",
        help = "Mining mode: <continuous|share-found|block-found>."
    )]
    mode: Mode,
    #[arg(long, help = "Number of <CPU_CORES> to use.")]
    cpu_cores: Option<usize>,
    #[arg(long, help = "Hash rate to <THROTTLE> to.")]
    throttle: Option<HashRate>,
    #[arg(long, help = "Disable version rolling.")]
    disable_version_rolling: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Share {
    pub enonce1: Extranonce,
    pub enonce2: Extranonce,
    pub job_id: JobId,
    pub nonce: Nonce,
    pub ntime: Ntime,
    pub username: Username,
    pub version_bits: Option<Version>,
}

impl Miner {
    pub(crate) async fn run(&self, cancel_token: CancellationToken) -> Result {
        info!(
            "Connecting to {} with user {}",
            self.stratum_endpoint, self.username
        );

        let endpoint = ensure_port(&self.stratum_endpoint);

        let backend = if let Some(authority) = self.authority_pubkey {
            Backend::Sv2 {
                endpoint,
                transport: sv2::client::Transport::Noise(authority),
                timeout: Duration::from_secs(10),
            }
        } else {
            Backend::Stratum(stratum::client::Client::new(
                endpoint,
                self.username.clone(),
                self.password.clone(),
                USER_AGENT.into(),
                Duration::from_secs(10),
            ))
        };

        let mut system = System::new()?;
        system.refresh_cpu_all();
        let available_cpu_cores = system.cpus().len();

        let cpu_cores = if let Some(cpu_cores) = self.cpu_cores {
            std::cmp::min(cpu_cores, available_cpu_cores)
        } else {
            available_cpu_cores
        };

        info!("Available CPU cores: {}", available_cpu_cores);
        info!("CPU cores to use: {}", cpu_cores);

        let shares = Controller::run(
            backend,
            self.username.clone(),
            cpu_cores,
            self.throttle,
            self.mode,
            self.disable_version_rolling,
            cancel_token,
        )
        .await?;

        println!("{}", serde_json::to_string_pretty(&shares)?);

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_miner_args(args: &str) -> Miner {
        match Arguments::try_parse_from(args.split_whitespace()) {
            Ok(arguments) => match arguments.subcommand {
                Subcommand::Miner(miner) => miner,
                subcommand => panic!("unexpected subcommand: {subcommand:?}"),
            },
            Err(err) => panic!("error parsing arguments: {err}"),
        }
    }

    #[test]
    fn parse_args() {
        parse_miner_args(
            "para miner parasite.wtf:42069 \
                --username bc1q8jx6g9ujlqmdx3jnt3ap6ll2fdwqjdkdgs959m.worker1.aed48ef@parasite.sati.pro \
                --password x",
        );
    }

    #[test]
    fn parse_args_with_authority_pubkey() {
        let key = "9bXiEd8boQVhq7WddEcERUL5tyyJVFYdU8th3HfbNXK3Yw6GRXh";
        let miner = parse_miner_args(&format!(
            "para miner parasite.wtf:34254 \
                --username bc1q8jx6g9ujlqmdx3jnt3ap6ll2fdwqjdkdgs959m.worker1 \
                --authority-pubkey {key}"
        ));

        assert_eq!(miner.authority_pubkey.unwrap().to_string(), key);
    }

    #[test]
    fn parse_args_with_cpu_cores() {
        let miner = parse_miner_args(
            "para miner parasite.wtf:42069 \
                --username bc1q8jx6g9ujlqmdx3jnt3ap6ll2fdwqjdkdgs959m.worker1.aed48ef@parasite.sati.pro \
                --password x \
                --cpu-cores 8
            ",
        );

        assert_eq!(miner.cpu_cores, Some(8));
    }

    #[test]
    fn parse_args_with_default_mode() {
        let miner = parse_miner_args(
            "para miner parasite.wtf:42069 \
            --username bc1q8jx6g9ujlqmdx3jnt3ap6ll2fdwqjdkdgs959m.worker1.aed48ef@parasite.sati.pro \
            --password x",
        );

        assert!(matches!(miner.mode, Mode::Continuous));
    }

    #[test]
    fn parse_args_with_mode_share_found() {
        let miner = parse_miner_args(
            "para miner parasite.wtf:42069 \
            --username bc1q8jx6g9ujlqmdx3jnt3ap6ll2fdwqjdkdgs959m.worker1.aed48ef@parasite.sati.pro \
            --password x \
            --mode share-found",
        );

        assert!(matches!(miner.mode, Mode::ShareFound));
    }

    #[test]
    fn parse_args_with_mode_block_found() {
        let miner = parse_miner_args(
            "para miner parasite.wtf:42069 \
            --username bc1q8jx6g9ujlqmdx3jnt3ap6ll2fdwqjdkdgs959m.worker1.aed48ef@parasite.sati.pro \
            --password x \
            --mode block-found",
        );

        assert!(matches!(miner.mode, Mode::BlockFound));
    }
}
