use super::*;

#[test]
#[timeout(300000)]
fn ping_pool() {
    let bitcoind = bitcoind();
    let pool = TestPool::spawn_with_args(&bitcoind, "");

    let stratum_endpoint = pool.stratum_endpoint();

    let mut ping =
        CommandBuilder::new(format!("ping --count 1 --timeout 10 {stratum_endpoint}")).spawn();

    let exit_status = ping.wait().unwrap();
    assert_eq!(exit_status.code(), Some(0));
}

#[tokio::test]
#[timeout(300000)]
#[ignore]
#[serial(heavy)]
async fn ping_ckpool() {
    let bitcoind = bitcoind();
    let ckpool = TestCkpool::spawn(&bitcoind).await;

    let stratum_endpoint = ckpool.stratum_endpoint();

    let username = signet_username();

    assert_eq!(
        CommandBuilder::new(format!("ping --count 1 --timeout 1 {stratum_endpoint}"))
            .spawn()
            .wait()
            .unwrap()
            .code(),
        Some(0)
    );

    assert_eq!(
        CommandBuilder::new("ping --count 1 --timeout 1 127.0.0.1:1234")
            .spawn()
            .wait()
            .unwrap()
            .code(),
        Some(1)
    );

    assert_eq!(
        CommandBuilder::new(format!(
            "ping --count 1 --timeout 1 --username {username} {stratum_endpoint}"
        ))
        .spawn()
        .wait()
        .unwrap()
        .code(),
        Some(0)
    );

    assert_eq!(CommandBuilder::new(format!(
        "ping --count 1 --timeout 1 --username {username} --password testpass {stratum_endpoint}"
    ))
    .spawn().wait().unwrap().code(), Some(0));

    assert_eq!(
        CommandBuilder::new("ping --count 1 --timeout 1 invalid.hostname.that.does.not.exist")
            .spawn()
            .wait()
            .unwrap()
            .code(),
        Some(1)
    );

    assert_eq!(
        CommandBuilder::new(format!("ping --count 3 --timeout 1 {stratum_endpoint}"))
            .spawn()
            .wait()
            .unwrap()
            .code(),
        Some(0)
    );
}
