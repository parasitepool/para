use {super::*, crate::test_psql::setup_test_schema, once_cell::sync::Lazy, pgtemp::PgTempDB};

static COMPILE_CKPOOL: Lazy<()> = Lazy::new(|| {
    stderr().write_all(b"compiling ckpool...\n").unwrap();
    stderr().flush().unwrap();

    let output = Command::new("bash")
        .arg("-c")
        .arg("cd ckpool && ./autogen.sh && ./configure --enable-sv2 --with-libpq && make")
        .output()
        .expect("ckpool build failed, try installing all dependencies first");

    if !output.status.success() {
        panic!(
            "ckpool build error: {}",
            String::from_utf8_lossy(&output.stderr)
        )
    }

    stderr().write_all(b"compilation complete.\n").unwrap();
    stderr().flush().unwrap();
});

pub(crate) struct TestCkpool {
    ckpool_handle: Child,
    ckpool_port: u16,
    sv2_port: u16,
    sv2_authority_pubkey: sv2::AuthorityPublicKey,
    _tempdir: Arc<TempDir>,
    _pg_db: PgTempDB,
}

impl TestCkpool {
    pub(crate) async fn spawn(bitcoind: &Bitcoind) -> Self {
        let tempdir = Arc::new(TempDir::new().unwrap());

        let sockdir = tempdir.path().join("tmp");
        fs::create_dir(&sockdir).unwrap();

        Lazy::force(&COMPILE_CKPOOL);

        let pg_db = pg_temp_db();
        setup_test_schema(pg_db.connection_uri()).await.unwrap();

        let ckpool_port = allocate_port();
        let sv2_port = loop {
            let port = allocate_port();
            if port != ckpool_port {
                break port;
            }
        };
        let zmq_port = bitcoind.zmq_port;

        let logdir = tempdir.path().join("logs");

        let ckpool_conf = tempdir.path().join("ckpool.conf");

        let ipc_socket = bitcoind.node_socket_path();

        fs::write(
            &ckpool_conf,
            format!(
                r#"{{
    "btcd" : [
        {{
            "url" : "127.0.0.1:{rpc_port}",
            "auth" : "satoshi",
            "pass" : "nakamoto",
            "notify" : true
        }}
    ],
    "database" : {{
        "hostname" : "localhost",
        "port" : {db_port},
        "dbname" : "{dbname}",
        "user" : "{db_user}",
        "pass" : "{db_pass}"
    }},
    "serverurl" : [
        "127.0.0.1:{ckpool_port}"
    ],
    "sv2url" : [
        "127.0.0.1:{sv2_port}"
    ],
    "btcaddress" : "{pool_address}",
    "btcsig" : "|parasite|",
    "blockpoll" : 10,
    "nonce1length" : 4,
    "nonce2length" : 8,
    "update_interval" : 10,
    "version_mask" : "1fffe000",
    "mindiff" : 1,
    "startdiff" : 1,
    "highdiff" : 1,
    "maxdiff" : 0,
    "zmqblock" : "tcp://127.0.0.1:{zmq_port}",
    "ipcmining" : "{ipc_socket}",
    "logdir" : "{logdir}"
}}"#,
                rpc_port = bitcoind.rpc_port,
                ipc_socket = ipc_socket.display(),
                logdir = logdir.display(),
                pool_address = POOL_ADDRESS,
                db_port = pg_db.db_port(),
                dbname = pg_db.db_name(),
                db_user = pg_db.db_user(),
                db_pass = pg_db.db_pass(),
            ),
        )
        .unwrap();

        let ckpool_handle = Command::new("./ckpool/src/ckpool")
            .arg("--parasite")
            .arg("--config")
            .arg(format!("{}", ckpool_conf.display()))
            .arg("--sockdir")
            .arg(format!("{}", sockdir.display()))
            .arg("--loglevel")
            .arg("7")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();

        let mut ckpool_handle = ckpool_handle;
        await_listener(&mut ckpool_handle, ckpool_port, "ckpool");
        await_listener(&mut ckpool_handle, sv2_port, "ckpool sv2");

        let log_path = logdir.join("ckpool.log");

        for _ in 0..100 {
            if let Ok(log) = fs::read_to_string(&log_path)
                && log.contains("Connected to bitcoind mining IPC")
                && log.contains("SV2 Noise server keys ready")
            {
                break;
            }

            thread::sleep(Duration::from_millis(50));
        }

        let log = fs::read_to_string(&log_path).unwrap_or_else(|e| e.to_string());
        let tail = log.get(log.len().saturating_sub(4000)..).unwrap_or(&log);

        assert!(
            log.contains("Connected to bitcoind mining IPC"),
            "ckpool never logged the mining IPC path, fell back to getblocktemplate; log tail:\n{tail}"
        );
        assert!(
            log.contains("SV2 Noise server keys ready"),
            "ckpool never initialized SV2 Noise server keys; log tail:\n{tail}"
        );

        let sv2_authority_pubkey = log
            .lines()
            .find_map(|line| {
                let (_, rest) = line.split_once("stratum2+tcp://<host>:<port>/")?;
                let key = rest.split(')').next()?;
                key.parse::<sv2::AuthorityPublicKey>().ok()
            })
            .unwrap_or_else(|| {
                panic!("failed to parse SV2 authority pubkey from ckpool log; log tail:\n{tail}")
            });

        Self {
            ckpool_handle,
            ckpool_port,
            sv2_port,
            sv2_authority_pubkey,
            _tempdir: tempdir,
            _pg_db: pg_db,
        }
    }

    pub(crate) fn stratum_endpoint(&self) -> String {
        format!("127.0.0.1:{}", self.ckpool_port)
    }

    pub(crate) fn database_url(&self) -> String {
        self._pg_db.connection_uri()
    }

    pub(crate) fn sv2_endpoint(&self) -> String {
        format!("127.0.0.1:{}", self.sv2_port)
    }

    pub(crate) fn sv2_authority_pubkey(&self) -> sv2::AuthorityPublicKey {
        self.sv2_authority_pubkey
    }
}

impl Drop for TestCkpool {
    fn drop(&mut self) {
        self.ckpool_handle.kill().unwrap();
        self.ckpool_handle.wait().unwrap();
    }
}

#[tokio::test]
#[timeout(300000)]
#[ignore]
#[serial(heavy)]
async fn share_is_written_to_database() {
    let bitcoind = bitcoind();
    let ckpool = TestCkpool::spawn(&bitcoind).await;

    let client = stratum::client::Client::new(
        ckpool.stratum_endpoint(),
        signet_username(),
        None,
        USER_AGENT.into(),
        Duration::from_secs(5),
    );

    let mut events = client.connect().await.unwrap();
    let (subscribe, _, _) = client.subscribe().await.unwrap();
    client.authorize().await.unwrap();

    let (notify, _) = wait_for_notify(&mut events).await;

    let _ = client
        .submit(
            notify.job_id,
            Extranonce::random(subscribe.enonce2_size),
            notify.ntime,
            Nonce::from(0),
            None,
        )
        .await;

    let pool = sqlx::PgPool::connect(&ckpool.database_url()).await.unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);

    loop {
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM shares")
            .fetch_one(&pool)
            .await
            .unwrap();

        if count > 0 {
            break;
        }

        assert!(
            tokio::time::Instant::now() < deadline,
            "share was not written to the database"
        );

        sleep(Duration::from_millis(50)).await;
    }
}
