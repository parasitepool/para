use super::*;

fn generate_descriptor() -> String {
    CommandBuilder::new("wallet --chain regtest generate")
        .run_and_deserialize_output::<para::subcommand::wallet::generate::Output>()
        .descriptor
}

async fn fund_wallet(bitcoind: &Bitcoind, descriptor: &str) -> String {
    let directory = TempDir::new().unwrap();
    let data_dir = directory.path().to_str().unwrap();

    let address = CommandBuilder::new(format!(
        "wallet \
         --chain regtest \
         --bitcoin-rpc-port {} \
         --bitcoin-rpc-username {} \
         --bitcoin-rpc-password {} \
         --data-dir {data_dir} \
         --descriptor {descriptor} \
         receive",
        bitcoind.rpc_port, bitcoind.rpc_user, bitcoind.rpc_password,
    ))
    .run_and_deserialize_output::<para::subcommand::wallet::receive::Output>()
    .address
    .assume_checked()
    .to_string();

    generate_to_address(bitcoind, 101, &address).await;

    address
}

async fn send_to_address_without_mining(
    bitcoind: &Bitcoind,
    funding_descriptor: &str,
    address: &str,
    amount: u64,
) -> bitcoin::Txid {
    let directory = TempDir::new().unwrap();
    let data_dir = directory.path().to_str().unwrap();

    CommandBuilder::new(format!(
        "wallet \
         --chain regtest \
         --bitcoin-rpc-port {} \
         --bitcoin-rpc-username {} \
         --bitcoin-rpc-password {} \
         --data-dir {data_dir} \
         --descriptor {funding_descriptor} \
         send --fee-rate 1 --address {address} --amount {amount}",
        bitcoind.rpc_port, bitcoind.rpc_user, bitcoind.rpc_password,
    ))
    .run_and_deserialize_output::<para::subcommand::wallet::send::Output>()
    .txid
}

async fn pay_address(bitcoind: &Bitcoind, funding_descriptor: &str, address: &str, amount: u64) {
    send_to_address_without_mining(bitcoind, funding_descriptor, address, amount).await;

    generate_to_address(bitcoind, 1, address).await;
}

async fn assert_in_mempool(bitcoind: &Bitcoind, txid: bitcoin::Txid) {
    bitcoind
        .client()
        .unwrap()
        .call_raw::<serde_json::Value>("getmempoolentry", &[json!(txid.to_string())])
        .await
        .unwrap();
}

async fn mine_tx_to_address(bitcoind: &Bitcoind, txid: bitcoin::Txid, address: &str) {
    let blocks = bitcoind
        .client()
        .unwrap()
        .call_raw::<Vec<String>>("generatetoaddress", &[json!(1), json!(address)])
        .await
        .unwrap();

    let block = bitcoind
        .client()
        .unwrap()
        .call_raw::<serde_json::Value>("getblock", &[json!(blocks[0])])
        .await
        .unwrap();

    let txids = block
        .get("tx")
        .and_then(|txids| txids.as_array())
        .expect("mined block should include tx ids");

    assert!(
        txids
            .iter()
            .any(|mined| mined.as_str() == Some(&txid.to_string())),
        "expected transaction {txid} in mined block {}",
        blocks[0],
    );
}

async fn add_order(
    router: &TestRouter,
    target: &str,
    hash_days: HashDays,
    hash_price: HashPrice,
) -> (u32, String, u64) {
    let response = router
        .add_order(&api::OrderRequest {
            upstream_target: target.parse().unwrap(),
            hash_days,
            hash_price,
            hash_rate: None,
            referrer: None,
        })
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::CREATED);
    let location = response
        .headers()
        .get("location")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();

    let body: api::OrderResponse = response.json().await.unwrap();

    assert_eq!(location, format!("/api/router/order/{}", body.order_id));

    (
        body.order_id,
        body.payment_address.assume_checked().to_string(),
        body.payment_amount.to_sat(),
    )
}

async fn current_hash_price(router: &TestRouter) -> HashPrice {
    let hash_price = router.get_status().await.unwrap().hash_price;
    assert!(hash_price.to_sats() > 0);
    hash_price
}

#[tokio::test]
#[timeout(300000)]
async fn router_auth_tiers() {
    let bitcoind = spawn_regtest();
    let descriptor = generate_descriptor();

    let router = TestRouter::spawn_with_probe_token(
        &descriptor,
        &bitcoind,
        "--http-api-token api --http-admin-token admin",
        Some("admin"),
    );

    let client = http_client();
    let status_url = format!("{}/api/router/status", router.api_endpoint());
    let users_url = format!("{}/api/router/users", router.api_endpoint());
    let system_url = format!("{}/api/system/status", router.api_endpoint());
    let cancel_url = format!("{}/api/router/order/999999/cancel", router.api_endpoint());
    let login_url = format!("{}/login", router.api_endpoint());
    let login_page = client.get(&login_url).send().await.unwrap();
    assert_eq!(login_page.status(), StatusCode::OK);
    assert!(login_page.text().await.unwrap().contains("login-form"));

    let no_redirect = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let home = no_redirect.get(router.api_endpoint()).send().await.unwrap();

    assert_eq!(home.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        home.headers().get(reqwest::header::LOCATION).unwrap(),
        "/login?next=%2F"
    );

    assert_eq!(
        client.get(&status_url).send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED,
    );
    assert_eq!(
        client.get(&users_url).send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED,
    );
    assert_eq!(
        client
            .get(&users_url)
            .bearer_auth("api")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK,
    );
    assert_eq!(
        client
            .get(&status_url)
            .bearer_auth("api")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK,
    );
    assert_eq!(
        client
            .get(&status_url)
            .bearer_auth("admin")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK,
    );
    assert_eq!(
        client
            .get(&system_url)
            .bearer_auth("api")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED,
    );
    assert_eq!(
        client
            .get(&system_url)
            .bearer_auth("admin")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK,
    );
    assert_eq!(
        client
            .post(&cancel_url)
            .bearer_auth("api")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED,
    );
    assert_eq!(
        client
            .post(cancel_url)
            .bearer_auth("admin")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND,
    );
    assert_eq!(
        client
            .post(&login_url)
            .json(&json!({ "token": "wrong" }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED,
    );

    let api_login = client
        .post(&login_url)
        .json(&json!({ "token": "api" }))
        .send()
        .await
        .unwrap();
    assert_eq!(api_login.status(), StatusCode::OK);
    let api_cookie = api_login
        .headers()
        .get(reqwest::header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();

    assert_eq!(
        client
            .get(&status_url)
            .header(reqwest::header::COOKIE, &api_cookie)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK,
    );
    let home = client
        .get(router.api_endpoint())
        .header(reqwest::header::COOKIE, &api_cookie)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    assert!(home.contains("navbar-logout"));
    assert!(!home.contains("navbar-login"));

    let login_redirect = client
        .get(&login_url)
        .header(reqwest::header::COOKIE, &api_cookie)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    assert!(login_redirect.contains("navbar-logout"));
    assert_eq!(
        client
            .get(&system_url)
            .header(reqwest::header::COOKIE, &api_cookie)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED,
    );

    let admin_login = client
        .post(login_url)
        .json(&json!({ "token": "admin" }))
        .send()
        .await
        .unwrap();
    assert_eq!(admin_login.status(), StatusCode::OK);
    let admin_cookie = admin_login
        .headers()
        .get(reqwest::header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();

    assert_eq!(
        client
            .get(system_url)
            .header(reqwest::header::COOKIE, admin_cookie)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK,
    );
}

async fn add_and_activate_order(
    router: &TestRouter,
    wallet_bitcoind: &Bitcoind,
    funding_descriptor: &str,
    target: &str,
    hashdays: HashDays,
    price: HashPrice,
) -> u32 {
    let (id, address, amount) = add_order(router, target, hashdays, price).await;

    pay_address(wallet_bitcoind, funding_descriptor, &address, amount).await;

    async_timeout(Duration::from_secs(30), async {
        loop {
            if let Ok(orders) = router.list_orders(None).await
                && orders
                    .iter()
                    .any(|o| o.id == id && o.status == OrderStatus::Active)
            {
                break;
            }
            sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .expect("Timeout waiting for order to become active");

    id
}

#[tokio::test]
#[timeout(300000)]
async fn router() {
    let pool_bitcoind = bitcoind();
    let wallet_bitcoind = spawn_regtest();
    let descriptor = generate_descriptor();
    let funding_descriptor = generate_descriptor();
    fund_wallet(&wallet_bitcoind, &funding_descriptor).await;

    let pool_username = signet_username();
    let miner_address = fund_wallet(&wallet_bitcoind, &generate_descriptor()).await;
    let miner_username = format!("{miner_address}.miner");

    let pool_a = TestPool::spawn_with_args(&pool_bitcoind, "--start-diff 0.00001");
    let pool_b = TestPool::spawn_with_args(&pool_bitcoind, "--start-diff 0.00001");

    let router = TestRouter::spawn(
        &descriptor,
        &wallet_bitcoind,
        "--start-diff 0.00001 --tick-interval 1",
    );

    let status = router.get_status().await.unwrap();
    assert_eq!(status.upstream.orders, 0);
    let hash_price = status.hash_price;

    add_and_activate_order(
        &router,
        &wallet_bitcoind,
        &funding_descriptor,
        &format!("{pool_username}@{}", pool_a.stratum_endpoint()),
        HashDays::new(1e5).unwrap(),
        hash_price,
    )
    .await;

    add_and_activate_order(
        &router,
        &wallet_bitcoind,
        &funding_descriptor,
        &format!("{pool_username}@{}", pool_b.stratum_endpoint()),
        HashDays::new(1e5).unwrap(),
        hash_price,
    )
    .await;

    let status = router.get_status().await.unwrap();
    assert_eq!(status.upstream.orders, 2);

    let mut miners = Vec::new();

    for _ in 0..3 {
        miners.push(
            CommandBuilder::new(format!(
                "miner {} --mode continuous --username {} --cpu-cores 1",
                router.stratum_endpoint(),
                miner_username
            ))
            .spawn(),
        );
    }

    async_timeout(Duration::from_secs(30), async {
        loop {
            if let Ok(status) = router.get_status().await
                && status.upstream.orders == 2
                && status.downstream.sessions >= 3
            {
                break;
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("Timeout waiting for 2 slots and 3 sessions");

    let status = router.get_status().await.unwrap();
    assert_eq!(status.upstream.orders, 2);
    assert_eq!(status.downstream.sessions, 3);
    assert_eq!(status.downstream.users, 1);
    assert_eq!(status.downstream.workers, 1);

    let users = router.get_users().await.unwrap();
    assert_eq!(users.len(), 1);
    assert_eq!(
        users[0].address.clone().assume_checked().to_string(),
        miner_address
    );
    assert_eq!(users[0].worker_count, 1);
    assert_eq!(users[0].session_count, 3);

    let matched = router
        .users_query("search=miner")
        .await
        .unwrap()
        .json::<Vec<api::UserSummary>>()
        .await
        .unwrap();

    assert_eq!(matched.len(), 1);

    let unmatched = router
        .users_query("search=zzzzzzzz")
        .await
        .unwrap()
        .json::<Vec<api::UserSummary>>()
        .await
        .unwrap();

    assert!(unmatched.is_empty());

    let user_count = http_client()
        .get(format!(
            "{}/api/router/users/count?search=miner",
            router.api_endpoint()
        ))
        .send()
        .await
        .unwrap()
        .json::<serde_json::Value>()
        .await
        .unwrap();
    assert_eq!(user_count["count"], 1);

    let invalid_limit = router.users_query("limit=foo").await.unwrap();
    assert_eq!(invalid_limit.status(), StatusCode::BAD_REQUEST);

    let invalid_cursor = router
        .users_query(&format!("cursor={miner_address}"))
        .await
        .unwrap();
    assert_eq!(invalid_cursor.status(), StatusCode::BAD_REQUEST);

    let address_sorted = router
        .users_query("sort=address&limit=1")
        .await
        .unwrap()
        .json::<Vec<api::UserSummary>>()
        .await
        .unwrap();
    assert_eq!(address_sorted.len(), 1);

    let after_address = router
        .users_query(&format!("sort=address&cursor={miner_address}"))
        .await
        .unwrap()
        .json::<Vec<api::UserSummary>>()
        .await
        .unwrap();
    assert!(after_address.is_empty());

    let user = router.get_user(&miner_address).await.unwrap();
    assert_eq!(
        user.address.clone().assume_checked().to_string(),
        miner_address
    );
    assert_eq!(user.session_count, 3);
    assert_eq!(user.workers.len(), 1);
    assert_eq!(user.workers[0].name, "miner");
    assert_eq!(user.sessions.len(), 3);

    drop(pool_a);

    async_timeout(Duration::from_secs(30), async {
        loop {
            if let Ok(status) = router.get_status().await
                && status.downstream.sessions >= 3
            {
                break;
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("Timeout waiting for miners to reconnect to remaining upstream");

    let status = router.get_status().await.unwrap();
    assert_eq!(status.downstream.sessions, 3);

    drop(pool_b);

    async_timeout(Duration::from_secs(30), async {
        loop {
            if let Ok(status) = router.get_status().await
                && status.downstream.sessions == 0
            {
                break;
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("Timeout waiting for all upstreams to disconnect");

    for mut miner in miners {
        miner.kill().unwrap();
        miner.wait().unwrap();
    }
}

#[tokio::test]
#[timeout(300000)]
async fn add_order_without_hashdays_rejected() {
    let wallet_bitcoind = spawn_regtest();
    let descriptor = generate_descriptor();

    let router = TestRouter::spawn(&descriptor, &wallet_bitcoind, "--start-diff 0.00001");

    let response = http_client()
        .post(format!("{}/api/router/order", router.api_endpoint()))
        .json(&json!({
            "upstream_target": {
                "endpoint": "bar:3333",
                "username": "foo"
            },
            "price": 1000,
        }))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
#[timeout(300000)]
async fn add_order_with_zero_hashdays_rejected() {
    let wallet_bitcoind = spawn_regtest();
    let descriptor = generate_descriptor();

    let router = TestRouter::spawn(&descriptor, &wallet_bitcoind, "--start-diff 0.00001");

    let response = router
        .add_order(&api::OrderRequest {
            upstream_target: "tb1qkrrl75qekv9ree0g2qt49j8vdynsvlc4kuctrc.worker@bar:3333"
                .parse()
                .unwrap(),
            hash_days: HashDays::new(0.0).unwrap(),
            hash_price: current_hash_price(&router).await,
            hash_rate: None,
            referrer: None,
        })
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(response.text().await.unwrap(), "hash days must be positive");
}

#[tokio::test]
#[timeout(300000)]
async fn add_order_price_overflow_rejected() {
    let wallet_bitcoind = spawn_regtest();
    let descriptor = generate_descriptor();

    let router = TestRouter::spawn(&descriptor, &wallet_bitcoind, "--start-diff 0.00001");

    let response = router
        .add_order(&api::OrderRequest {
            upstream_target: "tb1qkrrl75qekv9ree0g2qt49j8vdynsvlc4kuctrc.worker@bar:3333"
                .parse()
                .unwrap(),
            hash_days: HashDays::new(f64::MAX).unwrap(),
            hash_price: HashPrice::from_sats(u64::MAX),
            hash_rate: None,
            referrer: None,
        })
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(response.text().await.unwrap(), "price calculation overflow");
}

#[tokio::test]
#[timeout(300000)]
async fn add_order_rejects_price_below_minimum() {
    let wallet_bitcoind = spawn_regtest();
    let descriptor = generate_descriptor();

    let router = TestRouter::spawn(&descriptor, &wallet_bitcoind, "--start-diff 0.00001");

    let response = router
        .add_order(&api::OrderRequest {
            upstream_target: "tb1qkrrl75qekv9ree0g2qt49j8vdynsvlc4kuctrc.worker@bar:3333"
                .parse()
                .unwrap(),
            hash_days: HashDays::new(2e5).unwrap(),
            hash_price: HashPrice::from_sats(0),
            hash_rate: None,
            referrer: None,
        })
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert!(response.text().await.unwrap().contains("below minimum"));

    let hash_price = current_hash_price(&router).await;
    let hash_days = HashDays::new(2e5).unwrap();
    let (_, _, accepted_amount) = add_order(
        &router,
        "tb1qkrrl75qekv9ree0g2qt49j8vdynsvlc4kuctrc.worker@bar:3333",
        hash_days,
        hash_price,
    )
    .await;
    assert_eq!(
        accepted_amount,
        hash_price.total(hash_days).unwrap().to_sat()
    );

    let response = router
        .add_order(&api::OrderRequest {
            upstream_target: "tb1qkrrl75qekv9ree0g2qt49j8vdynsvlc4kuctrc.worker@bar:4444"
                .parse()
                .unwrap(),
            hash_days: HashDays::new(1e-10).unwrap(),
            hash_price,
            hash_rate: None,
            referrer: None,
        })
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert!(response.text().await.unwrap().contains("below dust limit"));
}

#[tokio::test]
#[timeout(300000)]
async fn order_detail() {
    let wallet_bitcoind = spawn_regtest();
    let descriptor = generate_descriptor();

    let router = TestRouter::spawn(&descriptor, &wallet_bitcoind, "--start-diff 0.00001");

    let hash_days = HashDays::new(1e5).unwrap();
    let (id, address, amount) = add_order(
        &router,
        "tb1qkrrl75qekv9ree0g2qt49j8vdynsvlc4kuctrc.worker@bar:3333",
        hash_days,
        current_hash_price(&router).await,
    )
    .await;

    let detail = router.get_order(id).await.unwrap();

    assert_eq!(detail.id, id);
    assert_eq!(detail.status, OrderStatus::Pending);
    assert_eq!(detail.requested_hash_days, Some(hash_days));
    assert_eq!(
        detail
            .payment_address
            .expect("bucket has address")
            .assume_checked()
            .to_string(),
        address,
    );
    assert_eq!(
        detail.payment_amount.expect("bucket has amount").to_sat(),
        amount,
    );
    assert!(detail.created_at_height.is_some());
    assert_eq!(detail.upstream.accepted_shares, 0);
    assert!(detail.sessions.is_empty());
    assert_eq!(detail.downstream.accepted_shares, 0);
    assert_eq!(detail.downstream.rejected_shares, 0);
    assert_eq!(
        detail.target_hashrate,
        Some(para::hash::HashRate::from_hps(1e5))
    );
}

#[tokio::test]
#[timeout(300000)]
async fn order_hash_rate_is_bounded_and_survives_restart() {
    use para::hash::HashRate;

    let bitcoind = spawn_regtest();
    let descriptor = generate_descriptor();

    let router = TestRouter::spawn(&descriptor, &bitcoind, "--start-diff 0.00001");

    let hash_price = current_hash_price(&router).await;
    let request = |hash_rate: f64| api::OrderRequest {
        upstream_target: "tb1qkrrl75qekv9ree0g2qt49j8vdynsvlc4kuctrc.worker@bar:3333"
            .parse()
            .unwrap(),
        hash_days: HashDays::new(1e5).unwrap(),
        hash_price,
        hash_rate: Some(HashRate::from_hps(hash_rate)),
        referrer: None,
    };

    for hash_rate in [0.0, 25e5] {
        let response = router.add_order(&request(hash_rate)).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert!(response.text().await.unwrap().contains("must be between"));
    }

    let response = router.add_order(&request(2e5)).await.unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    let id = response
        .json::<api::OrderResponse>()
        .await
        .unwrap()
        .order_id;

    let expected = Some(HashRate::from_hps(2e5));

    assert_eq!(
        router.get_order(id).await.unwrap().target_hashrate,
        expected
    );
    assert_eq!(
        router.list_orders(None).await.unwrap()[0].target_hashrate,
        expected
    );

    let router = router.restart(&descriptor, &bitcoind, "--start-diff 0.00001");

    assert_eq!(
        router.get_order(id).await.unwrap().target_hashrate,
        expected
    );
}

#[tokio::test]
#[timeout(300000)]
async fn order_activates_after_payment_output_is_spent_before_confirmation() {
    let pool_bitcoind = bitcoind();
    let wallet_bitcoind = spawn_regtest();
    let descriptor = generate_descriptor();
    let funding_descriptor = generate_descriptor();
    let funding_address = fund_wallet(&wallet_bitcoind, &funding_descriptor).await;

    let pool_username = signet_username();
    let miner_address = fund_wallet(&wallet_bitcoind, &generate_descriptor()).await;
    let miner_username = format!("{miner_address}.miner");

    let pool = TestPool::spawn_with_args(&pool_bitcoind, "--start-diff 0.00001");

    let router = TestRouter::spawn(
        &descriptor,
        &wallet_bitcoind,
        "--start-diff 0.00001 --tick-interval 1",
    );

    let (id, address, amount) = add_order(
        &router,
        &format!("{pool_username}@{}", pool.stratum_endpoint()),
        HashDays::new(1e5).unwrap(),
        current_hash_price(&router).await,
    )
    .await;

    let parent_txid =
        send_to_address_without_mining(&wallet_bitcoind, &funding_descriptor, &address, amount)
            .await;
    assert_in_mempool(&wallet_bitcoind, parent_txid).await;

    async_timeout(Duration::from_secs(30), async {
        loop {
            let detail = router.get_order(id).await;
            let status = router.get_status().await;
            if let (Ok(detail), Ok(status)) = (detail, status)
                && detail.status == OrderStatus::InMempool
                && status.upstream.orders == 0
            {
                break;
            }
            sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .expect("unconfirmed full payment should mark the order in mempool without activating it");

    let child_amount = amount
        .checked_sub(10_000)
        .expect("test payment amount should leave room for fees");
    let directory = TempDir::new().unwrap();
    let data_dir = directory.path().to_str().unwrap();
    let child_txid = CommandBuilder::new(format!(
        "wallet \
         --chain regtest \
         --bitcoin-rpc-port {} \
         --bitcoin-rpc-username {} \
         --bitcoin-rpc-password {} \
         --data-dir {data_dir} \
         --descriptor {descriptor} \
         send --fee-rate 1 --address {funding_address} --amount {child_amount}",
        wallet_bitcoind.rpc_port, wallet_bitcoind.rpc_user, wallet_bitcoind.rpc_password,
    ))
    .run_and_deserialize_output::<para::subcommand::wallet::send::Output>()
    .txid;
    assert_in_mempool(&wallet_bitcoind, child_txid).await;

    generate_to_address(&wallet_bitcoind, 1, &funding_address).await;

    async_timeout(Duration::from_secs(30), async {
        loop {
            if let Ok(detail) = router.get_order(id).await
                && detail.status == OrderStatus::Active
            {
                break;
            }
            sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .expect("order should activate after the spent payment output confirms");

    let mut miner = CommandBuilder::new(format!(
        "miner {} --mode continuous --username {} --cpu-cores 1",
        router.stratum_endpoint(),
        miner_username
    ))
    .spawn();

    async_timeout(Duration::from_secs(60), async {
        loop {
            if let Ok(detail) = router.get_order(id).await
                && (detail.downstream.accepted_shares > 0
                    || detail.downstream.accepted_work.as_f64() > 0.0)
            {
                break;
            }
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("active order should receive miner work");

    miner.kill().unwrap();
    miner.wait().unwrap();
}

#[tokio::test]
#[timeout(300000)]
async fn orders() {
    let pool_bitcoind = bitcoind();
    let wallet_bitcoind = spawn_regtest();
    let descriptor = generate_descriptor();
    let funding_descriptor = generate_descriptor();
    fund_wallet(&wallet_bitcoind, &funding_descriptor).await;

    let username = signet_username();

    let pool_a = TestPool::spawn_with_args(&pool_bitcoind, "--start-diff 0.00001");
    let pool_b = TestPool::spawn_with_args(&pool_bitcoind, "--start-diff 0.00001");

    let router = TestRouter::spawn(
        &descriptor,
        &wallet_bitcoind,
        "--start-diff 0.00001 --tick-interval 1",
    );

    let status = router.get_status().await.unwrap();
    assert_eq!(status.upstream.orders, 0);
    let hash_price = status.hash_price;

    let response = router
        .add_order(&api::OrderRequest {
            hash_days: HashDays::new(1e5).unwrap(),
            upstream_target: format!("{username}@127.0.0.1:1").parse().unwrap(),
            hash_price,
            hash_rate: None,
            referrer: None,
        })
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::CREATED);

    add_and_activate_order(
        &router,
        &wallet_bitcoind,
        &funding_descriptor,
        &format!("{username}@{}", pool_a.stratum_endpoint()),
        HashDays::new(1e5).unwrap(),
        hash_price,
    )
    .await;

    add_and_activate_order(
        &router,
        &wallet_bitcoind,
        &funding_descriptor,
        &format!("{username}@{}", pool_b.stratum_endpoint()),
        HashDays::new(1e5).unwrap(),
        hash_price,
    )
    .await;

    let status = router.get_status().await.unwrap();
    assert_eq!(status.upstream.orders, 2);

    let response = router.cancel_order(9999).await.unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    let active_id = router
        .list_orders(None)
        .await
        .unwrap()
        .iter()
        .find(|o| o.status == OrderStatus::Active)
        .unwrap()
        .id;
    let response = router.cancel_order(active_id).await.unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);

    let status = router.get_status().await.unwrap();
    assert_eq!(status.upstream.orders, 1);
}

#[tokio::test]
#[timeout(300000)]
async fn cancelled_order_stays_cancelled_during_activation() {
    let wallet_bitcoind = spawn_regtest();
    let descriptor = generate_descriptor();
    let funding_descriptor = generate_descriptor();
    fund_wallet(&wallet_bitcoind, &funding_descriptor).await;

    let stalled_port = allocate_port();
    let (accepted_tx, mut accepted_rx) = mpsc::channel(1);
    let stalled_server = tokio::spawn(async move {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", stalled_port))
            .await
            .unwrap();
        let (_stream, _) = listener.accept().await.unwrap();
        accepted_tx.send(()).await.ok();
        sleep(Duration::from_secs(10)).await;
    });

    let router = TestRouter::spawn(
        &descriptor,
        &wallet_bitcoind,
        "--tick-interval 1 --timeout 2",
    );

    let (id, address, amount) = add_order(
        &router,
        &format!("{}@127.0.0.1:{stalled_port}", signet_username()),
        HashDays::new(1e5).unwrap(),
        current_hash_price(&router).await,
    )
    .await;

    pay_address(&wallet_bitcoind, &funding_descriptor, &address, amount).await;

    async_timeout(Duration::from_secs(30), accepted_rx.recv())
        .await
        .expect("Timeout waiting for activation connection")
        .expect("stalled upstream should report activation connection");

    let response = router.cancel_order(id).await.unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);

    sleep(Duration::from_secs(3)).await;

    let status = router.get_status().await.unwrap();
    let orders = router.list_orders(None).await.unwrap();
    let order = orders.iter().find(|order| order.id == id).unwrap();

    assert_eq!(order.status, OrderStatus::Cancelled);
    assert_eq!(order.review, Review::Flagged);
    assert_eq!(status.upstream.orders, 0);

    stalled_server.abort();
}

async fn wait_for_status(router: &TestRouter, id: u32, expected: OrderStatus) {
    async_timeout(Duration::from_secs(60), async {
        loop {
            if let Ok(order) = router.get_order(id).await
                && order.status == expected
            {
                break;
            }
            sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("order {id} did not reach status {expected:?}"));
}

async fn wait_for_review(router: &TestRouter, id: u32, expected: Review) {
    async_timeout(Duration::from_secs(60), async {
        loop {
            if let Ok(order) = router.get_order(id).await
                && order.review == expected
            {
                break;
            }
            sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("order {id} did not reach review {expected:?}"));
}

#[tokio::test]
#[timeout(300000)]
async fn late_payment_flag_is_cleared_and_survives_restart() {
    let bitcoind = spawn_regtest();
    let descriptor = generate_descriptor();
    let funding_descriptor = generate_descriptor();
    let funding_address = fund_wallet(&bitcoind, &funding_descriptor).await;

    let router = TestRouter::spawn(&descriptor, &bitcoind, "--tick-interval 1");

    let (id, address, amount) = add_order(
        &router,
        &format!("{}@127.0.0.1:1", signet_username()),
        HashDays::new(1e5).unwrap(),
        current_hash_price(&router).await,
    )
    .await;

    generate_to_address(&bitcoind, 8, &funding_address).await;
    wait_for_status(&router, id, OrderStatus::Expired).await;

    pay_address(&bitcoind, &funding_descriptor, &address, amount).await;
    wait_for_review(&router, id, Review::Flagged).await;

    let refund_txid =
        send_to_address_without_mining(&bitcoind, &descriptor, &funding_address, amount / 2).await;
    mine_tx_to_address(&bitcoind, refund_txid, &funding_address).await;
    wait_for_review(&router, id, Review::Flagged).await;

    let response = router.clear_order(id).await.unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    wait_for_review(&router, id, Review::Cleared).await;

    let router = router.restart(&descriptor, &bitcoind, "--tick-interval 1");

    let order = router.get_order(id).await.unwrap();
    assert_eq!(order.status, OrderStatus::Expired);
    assert_eq!(order.review, Review::Cleared);
}

#[derive(Deserialize)]
struct RefundResponse {
    psbt: String,
    destination: String,
    amount: u64,
    outpoints: Vec<bitcoin::OutPoint>,
    fee_rate: u64,
}

#[tokio::test]
#[timeout(300000)]
async fn refund_order_builds_unsigned_psbt() {
    let bitcoind = spawn_regtest();
    let descriptor = generate_descriptor();
    let funding_descriptor = generate_descriptor();
    fund_wallet(&bitcoind, &funding_descriptor).await;

    let router = TestRouter::spawn(&descriptor, &bitcoind, "--tick-interval 1");

    let buyer_address = fund_wallet(&bitcoind, &generate_descriptor()).await;

    let (id, address, amount) = add_order(
        &router,
        &format!("{buyer_address}.buyer@127.0.0.1:1"),
        HashDays::new(1e5).unwrap(),
        current_hash_price(&router).await,
    )
    .await;

    pay_address(&bitcoind, &funding_descriptor, &address, amount).await;

    let response = async_timeout(Duration::from_secs(30), async {
        loop {
            let response = router
                .refund_order(id, &serde_json::json!({}))
                .await
                .unwrap();

            if response.status() == StatusCode::OK {
                break response;
            }

            sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .expect("refund did not become available");

    assert_eq!(response.status(), StatusCode::OK);

    let refund: RefundResponse = response.json().await.unwrap();

    assert_eq!(refund.destination, buyer_address);
    assert!(refund.amount < amount);
    assert_eq!(refund.outpoints.len(), 1);
    assert_eq!(refund.fee_rate, 1);

    let psbt: bitcoin::Psbt = refund.psbt.parse().unwrap();

    assert_eq!(refund.amount, psbt.unsigned_tx.output[0].value.to_sat());

    assert_eq!(psbt.unsigned_tx.input.len(), 1);
    assert_eq!(
        psbt.unsigned_tx.input[0].previous_output,
        refund.outpoints[0],
    );
    assert_eq!(psbt.unsigned_tx.output.len(), 1);
    assert_eq!(
        psbt.unsigned_tx.output[0].script_pubkey,
        buyer_address
            .parse::<Address<NetworkUnchecked>>()
            .unwrap()
            .assume_checked()
            .script_pubkey(),
    );
    assert!(psbt.inputs[0].final_script_witness.is_none());

    let response = router
        .refund_order(id + 1, &serde_json::json!({ "fee_rate": 1 }))
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
#[timeout(300000)]
async fn order_survives_upstream_bounce_and_drops_sessions() {
    let pool_bitcoind = bitcoind();
    let wallet_bitcoind = spawn_regtest();
    let descriptor = generate_descriptor();
    let funding_descriptor = generate_descriptor();
    fund_wallet(&wallet_bitcoind, &funding_descriptor).await;

    let pool_username = signet_username();
    let miner_address = fund_wallet(&wallet_bitcoind, &generate_descriptor()).await;
    let miner_username = format!("{miner_address}.miner");

    let port = allocate_port();
    let pool = TestPool::spawn_on_port(&pool_bitcoind, port, "--start-diff 0.00001");

    let router = TestRouter::spawn(
        &descriptor,
        &wallet_bitcoind,
        "--start-diff 0.00001 --tick-interval 1",
    );

    let id = add_and_activate_order(
        &router,
        &wallet_bitcoind,
        &funding_descriptor,
        &format!("{pool_username}@127.0.0.1:{port}"),
        HashDays::new(1e5).unwrap(),
        current_hash_price(&router).await,
    )
    .await;

    let mut miner = CommandBuilder::new(format!(
        "miner {} --mode continuous --username {} --cpu-cores 1",
        router.stratum_endpoint(),
        miner_username
    ))
    .spawn();

    async_timeout(Duration::from_secs(30), async {
        loop {
            if let Ok(status) = router.get_status().await
                && status.downstream.sessions >= 1
            {
                break;
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("miner session should establish");

    drop(pool);

    async_timeout(Duration::from_secs(10), async {
        loop {
            let status = router.get_status().await;
            let detail = router.get_order(id).await;
            if let (Ok(status), Ok(detail)) = (status, detail)
                && detail.status == OrderStatus::Active
                && detail.sessions.is_empty()
                && status.downstream.sessions == 0
            {
                break;
            }
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("on upstream drop: order stays Active, sessions drop to zero");

    let _pool = TestPool::spawn_on_port(&pool_bitcoind, port, "--start-diff 0.00001");

    async_timeout(Duration::from_secs(30), async {
        loop {
            let detail = router.get_order(id).await.unwrap();
            if detail.status == OrderStatus::Active && !detail.sessions.is_empty() {
                break;
            }
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("order should reconnect once the upstream is back");

    miner.kill().unwrap();
    miner.wait().unwrap();
}

#[tokio::test]
#[timeout(300000)]
async fn order_fulfilled_on_hashdays_reached() {
    let pool_bitcoind = bitcoind();
    let wallet_bitcoind = spawn_regtest();
    let descriptor = generate_descriptor();
    let funding_descriptor = generate_descriptor();
    fund_wallet(&wallet_bitcoind, &funding_descriptor).await;

    let pool_username = signet_username();
    let miner_address = fund_wallet(&wallet_bitcoind, &generate_descriptor()).await;
    let miner_username = format!("{miner_address}.miner");

    let pool = TestPool::spawn_with_args(&pool_bitcoind, "--start-diff 0.00001");

    let router = TestRouter::spawn(
        &descriptor,
        &wallet_bitcoind,
        "--start-diff 0.00001 --tick-interval 1",
    );

    add_and_activate_order(
        &router,
        &wallet_bitcoind,
        &funding_descriptor,
        &format!("{pool_username}@{}", pool.stratum_endpoint()),
        HashDays::new(1.0).unwrap(),
        current_hash_price(&router).await,
    )
    .await;

    let status = router.get_status().await.unwrap();
    assert_eq!(status.upstream.orders, 1);

    let mut miner = CommandBuilder::new(format!(
        "miner {} --mode continuous --username {} --cpu-cores 1",
        router.stratum_endpoint(),
        miner_username
    ))
    .spawn();

    async_timeout(Duration::from_secs(60), async {
        loop {
            if let Ok(orders) = router.list_orders(None).await
                && orders.iter().any(|o| o.status == OrderStatus::Fulfilled)
            {
                break;
            }
            sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .expect("Timeout waiting for order to be fulfilled");

    let status = router.get_status().await.unwrap();
    assert_eq!(status.upstream.orders, 0);

    let orders = router.list_orders(None).await.unwrap();
    let fulfilled = orders
        .iter()
        .find(|o| o.status == OrderStatus::Fulfilled)
        .unwrap();

    assert_eq!(
        fulfilled.requested_hash_days,
        Some(HashDays::new(1.0).unwrap())
    );
    assert!(fulfilled.delivered_hash_days >= HashDays::new(1.0).unwrap());

    miner.kill().unwrap();
    miner.wait().unwrap();
}

#[tokio::test]
#[timeout(300000)]
async fn router_rejects_incompatible_resumed_enonce1() {
    let pool_bitcoind = bitcoind();
    let wallet_bitcoind = spawn_regtest();
    let descriptor = generate_descriptor();
    let funding_descriptor = generate_descriptor();
    fund_wallet(&wallet_bitcoind, &funding_descriptor).await;

    let upstream_username = signet_username();
    let miner_address = fund_wallet(&wallet_bitcoind, &generate_descriptor()).await;
    let miner_username = format!("{miner_address}.miner")
        .parse::<Username>()
        .unwrap();

    let pool = TestPool::spawn_with_args(
        &pool_bitcoind,
        "--start-diff 0.00001 --enonce1-size 4 --enonce2-size 8",
    );

    let router = TestRouter::spawn(
        &descriptor,
        &wallet_bitcoind,
        "--start-diff 0.00001 --tick-interval 1",
    );
    let hash_price = current_hash_price(&router).await;

    add_and_activate_order(
        &router,
        &wallet_bitcoind,
        &funding_descriptor,
        &format!("{}@{}", upstream_username, pool.stratum_endpoint()),
        HashDays::new(1e5).unwrap(),
        hash_price,
    )
    .await;

    let client_a = stratum::client::Client::new(
        router.stratum_endpoint(),
        miner_username.clone(),
        None,
        USER_AGENT.into(),
        Duration::from_secs(5),
    );
    let events_a = client_a.connect().await.unwrap();

    let bogus = Extranonce::random(8);
    let (subscribe_a, _, _) = client_a
        .subscribe_with_enonce1(Some(bogus.clone()))
        .await
        .unwrap();

    assert_ne!(subscribe_a.enonce1, bogus);
    assert_eq!(subscribe_a.enonce1.len(), 4 + ENONCE1_EXTENSION_SIZE);

    client_a.authorize().await.unwrap();

    let client_b = stratum::client::Client::new(
        router.stratum_endpoint(),
        miner_username,
        None,
        USER_AGENT.into(),
        Duration::from_secs(5),
    );
    let events_b = client_b.connect().await.unwrap();

    let (subscribe_b, _, _) = client_b
        .subscribe_with_enonce1(Some(subscribe_a.enonce1.clone()))
        .await
        .unwrap();

    assert_ne!(subscribe_b.enonce1, subscribe_a.enonce1);
    assert_eq!(subscribe_b.enonce1.len(), 4 + ENONCE1_EXTENSION_SIZE);

    client_b.authorize().await.unwrap();

    client_a.disconnect().await;
    drop(events_a);
    client_b.disconnect().await;
    drop(events_b);
}

#[tokio::test]
#[timeout(300000)]
async fn greet_drops_concurrent_probes_independently() {
    let wallet_bitcoind = spawn_regtest();
    let descriptor = generate_descriptor();

    let router = TestRouter::spawn(
        &descriptor,
        &wallet_bitcoind,
        "--start-diff 0.00001 --tick-interval 1",
    );

    let mut stream_a = tokio::net::TcpStream::connect(router.stratum_endpoint())
        .await
        .unwrap();
    let mut stream_b = tokio::net::TcpStream::connect(router.stratum_endpoint())
        .await
        .unwrap();

    let start = Instant::now();

    async_timeout(Duration::from_secs(5), async {
        use tokio::io::AsyncReadExt;

        let mut buf = [0u8; 1];
        assert_eq!(stream_a.read(&mut buf).await.unwrap(), 0);
        assert_eq!(stream_b.read(&mut buf).await.unwrap(), 0);
    })
    .await
    .expect("Timeout waiting for probes to be dropped concurrently");

    assert!(
        start.elapsed() < Duration::from_secs(5),
        "probes were dropped serially: {:?}",
        start.elapsed()
    );

    let status = router.get_status().await.unwrap();
    assert_eq!(status.downstream.users, 0);
    assert_eq!(status.downstream.sessions, 0);
}

#[tokio::test]
#[timeout(300000)]
async fn filter_orders() {
    let wallet_bitcoind = spawn_regtest();
    let descriptor = generate_descriptor();

    let router = TestRouter::spawn(
        &descriptor,
        &wallet_bitcoind,
        "--start-diff 0.00001 --tick-interval 1",
    );

    let username_a = signet_username();
    let username_b = "tb1qkrrl75qekv9ree0g2qt49j8vdynsvlc4kuctrc.bar"
        .parse::<Username>()
        .unwrap();
    let hash_price = current_hash_price(&router).await;

    let (id_a1, payment_a1, _) = add_order(
        &router,
        &format!("{username_a}@foo:3333"),
        HashDays::new(1e5).unwrap(),
        hash_price,
    )
    .await;

    let (id_a2, payment_a2, _) = add_order(
        &router,
        &format!("{username_a}@foo:4444"),
        HashDays::new(1e5).unwrap(),
        hash_price,
    )
    .await;

    let (id_b, payment_b, _) = add_order(
        &router,
        &format!("{username_b}@foo:5555"),
        HashDays::new(1e5).unwrap(),
        hash_price,
    )
    .await;

    let all = router.list_orders(None).await.unwrap();

    assert_eq!(all.len(), 3);

    let filtered_a = router
        .list_orders(Some(
            &username_a.address().clone().assume_checked().to_string(),
        ))
        .await
        .unwrap();

    assert_eq!(filtered_a.len(), 2);

    let filtered_b = router
        .list_orders(Some(
            &username_b.address().clone().assume_checked().to_string(),
        ))
        .await
        .unwrap();

    assert_eq!(filtered_b.len(), 1);

    let filtered_payment = router.list_orders(Some(&payment_a1)).await.unwrap();

    assert_eq!(filtered_payment.len(), 1);
    assert_eq!(filtered_payment[0].id, id_a1);

    let search_payment = router
        .list_orders_query(&format!("search={}", urlencoding::encode(&payment_a2)))
        .await
        .unwrap()
        .json::<Vec<api::OrderSummary>>()
        .await
        .unwrap();

    assert_eq!(search_payment.len(), 1);
    assert_eq!(search_payment[0].id, id_a2);

    let search_endpoint = router
        .list_orders_query(&format!("search={}", urlencoding::encode("foo:5555")))
        .await
        .unwrap()
        .json::<Vec<api::OrderSummary>>()
        .await
        .unwrap();

    assert_eq!(search_endpoint.len(), 1);
    assert_eq!(search_endpoint[0].id, id_b);

    let search_target = router
        .list_orders_query(&format!(
            "search={}",
            urlencoding::encode(&format!("{username_b}@foo:5555"))
        ))
        .await
        .unwrap()
        .json::<Vec<api::OrderSummary>>()
        .await
        .unwrap();

    assert_eq!(search_target.len(), 1);
    assert_eq!(search_target[0].id, id_b);

    let response = router.cancel_order(id_a1).await.unwrap();

    assert_eq!(response.status(), StatusCode::NO_CONTENT);

    let pending_or_cancelled = router
        .list_orders_query("status=pending&status=cancelled")
        .await
        .unwrap()
        .json::<Vec<api::OrderSummary>>()
        .await
        .unwrap();

    assert_eq!(pending_or_cancelled.len(), 3);

    let cancelled_payment_search = router
        .list_orders_query(&format!(
            "status=cancelled&search={}",
            urlencoding::encode(&payment_a1)
        ))
        .await
        .unwrap()
        .json::<Vec<api::OrderSummary>>()
        .await
        .unwrap();

    assert_eq!(cancelled_payment_search.len(), 1);
    assert_eq!(cancelled_payment_search[0].id, id_a1);

    let cancelled_other_payment_search = router
        .list_orders_query(&format!(
            "status=cancelled&search={}",
            urlencoding::encode(&payment_b)
        ))
        .await
        .unwrap()
        .json::<Vec<api::OrderSummary>>()
        .await
        .unwrap();

    assert!(cancelled_other_payment_search.is_empty());

    let review_clean = router
        .list_orders_query("review=clean")
        .await
        .unwrap()
        .json::<Vec<api::OrderSummary>>()
        .await
        .unwrap();

    assert_eq!(review_clean.len(), 3);

    let buckets = router
        .list_orders_query("kind=bucket")
        .await
        .unwrap()
        .json::<Vec<api::OrderSummary>>()
        .await
        .unwrap();
    assert_eq!(buckets.len(), 3);

    let sinks = router
        .list_orders_query("kind=sink")
        .await
        .unwrap()
        .json::<Vec<api::OrderSummary>>()
        .await
        .unwrap();
    assert!(sinks.is_empty());

    let invalid_kind = router.list_orders_query("kind=unknown").await.unwrap();
    assert_eq!(invalid_kind.status(), StatusCode::BAD_REQUEST);

    let limited_response = router.list_orders_query("limit=1").await.unwrap();
    assert_eq!(limited_response.headers()["x-limit"], "1");
    assert_eq!(
        limited_response.headers()["x-next-cursor"]
            .to_str()
            .unwrap(),
        id_b.to_string()
    );
    let limited = limited_response
        .json::<Vec<api::OrderSummary>>()
        .await
        .unwrap();

    assert_eq!(limited.len(), 1);
    assert_eq!(limited[0].id, id_b);

    let first_page_response = router.list_orders_query("limit=2").await.unwrap();
    assert_eq!(
        first_page_response.headers()["x-next-cursor"]
            .to_str()
            .unwrap(),
        id_a2.to_string()
    );
    let first_page = first_page_response
        .json::<Vec<api::OrderSummary>>()
        .await
        .unwrap();

    assert_eq!(
        first_page.iter().map(|order| order.id).collect::<Vec<_>>(),
        [id_b, id_a2]
    );

    let second_page_response = router
        .list_orders_query(&format!("limit=1&cursor={id_a2}"))
        .await
        .unwrap();
    assert!(!second_page_response.headers().contains_key("x-next-cursor"));
    let second_page = second_page_response
        .json::<Vec<api::OrderSummary>>()
        .await
        .unwrap();

    assert_eq!(second_page.len(), 1);
    assert_eq!(second_page[0].id, id_a1);

    let after_last = router
        .list_orders_query(&format!("cursor={id_a1}"))
        .await
        .unwrap()
        .json::<Vec<api::OrderSummary>>()
        .await
        .unwrap();

    assert!(after_last.is_empty());

    let invalid_cursor = router.list_orders_query("cursor=nope").await.unwrap();
    assert_eq!(invalid_cursor.status(), StatusCode::BAD_REQUEST);

    let zero_limit = router.list_orders_query("limit=0").await.unwrap();
    assert_eq!(zero_limit.status(), StatusCode::BAD_REQUEST);

    let clamped = router.list_orders_query("limit=1000").await.unwrap();
    assert_eq!(clamped.headers()["x-limit"], "500");
    assert!(!clamped.headers().contains_key("x-next-cursor"));

    let count_all = http_client()
        .get(format!("{}/api/router/orders/count", router.api_endpoint()))
        .send()
        .await
        .unwrap()
        .json::<serde_json::Value>()
        .await
        .unwrap();
    assert_eq!(count_all["count"], 3);

    let count_address = http_client()
        .get(format!(
            "{}/api/router/orders/count?address={}",
            router.api_endpoint(),
            urlencoding::encode(&username_a.address().clone().assume_checked().to_string())
        ))
        .send()
        .await
        .unwrap()
        .json::<serde_json::Value>()
        .await
        .unwrap();
    assert_eq!(count_address["count"], 2);

    let count_fulfilled = http_client()
        .get(format!(
            "{}/api/router/orders/count?status=fulfilled",
            router.api_endpoint()
        ))
        .send()
        .await
        .unwrap()
        .json::<serde_json::Value>()
        .await
        .unwrap();
    assert_eq!(count_fulfilled["count"], 0);

    for (kind, expected) in [("bucket", 3), ("sink", 0)] {
        let count = http_client()
            .get(format!(
                "{}/api/router/orders/count?kind={kind}",
                router.api_endpoint()
            ))
            .send()
            .await
            .unwrap()
            .json::<serde_json::Value>()
            .await
            .unwrap();
        assert_eq!(count["count"], expected);
    }

    let count_with_cursor = http_client()
        .get(format!(
            "{}/api/router/orders/count?cursor={id_a1}",
            router.api_endpoint()
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(count_with_cursor.status(), StatusCode::BAD_REQUEST);

    let invalid_status = router.list_orders_query("status=unknown").await.unwrap();

    assert_eq!(invalid_status.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
#[timeout(300000)]
async fn order_transitions_to_in_mempool_then_active() {
    let pool_bitcoind = bitcoind();
    let wallet_bitcoind = spawn_regtest();
    let descriptor = generate_descriptor();
    let funding_descriptor = generate_descriptor();
    let funding_address = fund_wallet(&wallet_bitcoind, &funding_descriptor).await;

    let pool = TestPool::spawn_with_args(&pool_bitcoind, "--start-diff 0.00001");
    let username = signet_username();

    let router = TestRouter::spawn(
        &descriptor,
        &wallet_bitcoind,
        "--start-diff 0.00001 --tick-interval 1",
    );

    let (id, address, amount) = add_order(
        &router,
        &format!("{username}@{}", pool.stratum_endpoint()),
        HashDays::new(1e5).unwrap(),
        current_hash_price(&router).await,
    )
    .await;

    let detail = router.get_order(id).await.unwrap();
    assert_eq!(detail.status, OrderStatus::Pending);

    send_to_address_without_mining(&wallet_bitcoind, &funding_descriptor, &address, amount).await;

    async_timeout(Duration::from_secs(30), async {
        loop {
            if let Ok(detail) = router.get_order(id).await
                && detail.status == OrderStatus::InMempool
            {
                break;
            }
            sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .expect("unconfirmed payment should transition order to InMempool");

    generate_to_address(&wallet_bitcoind, 1, &funding_address).await;

    async_timeout(Duration::from_secs(30), async {
        loop {
            if let Ok(detail) = router.get_order(id).await
                && detail.status == OrderStatus::Active
            {
                break;
            }
            sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .expect("confirmed payment should transition order to Active");
}

#[tokio::test]
#[timeout(300000)]
async fn router_persists_order_stats_across_restart() {
    let pool_bitcoind = bitcoind();
    let wallet_bitcoind = spawn_regtest();
    let descriptor = generate_descriptor();
    let funding_descriptor = generate_descriptor();
    fund_wallet(&wallet_bitcoind, &funding_descriptor).await;

    let pool_username = signet_username();
    let miner_address = fund_wallet(&wallet_bitcoind, &generate_descriptor()).await;
    let miner_username = format!("{miner_address}.miner");

    let port = allocate_port();
    let _pool = TestPool::spawn_on_port(&pool_bitcoind, port, "--start-diff 0.00001");

    let router = TestRouter::spawn(
        &descriptor,
        &wallet_bitcoind,
        "--start-diff 0.00001 --tick-interval 1",
    );

    let order_id = add_and_activate_order(
        &router,
        &wallet_bitcoind,
        &funding_descriptor,
        &format!("{pool_username}@127.0.0.1:{port}"),
        HashDays::new(1e5).unwrap(),
        current_hash_price(&router).await,
    )
    .await;

    let mut miner = CommandBuilder::new(format!(
        "miner --mode share-found --username {miner_username} {} --cpu-cores 1",
        router.stratum_endpoint()
    ))
    .spawn();

    miner.wait().unwrap();

    async_timeout(Duration::from_secs(30), async {
        loop {
            if let Ok(detail) = router.get_order(order_id).await
                && detail.status == OrderStatus::Active
                && detail.upstream.accepted_shares >= 1
            {
                break;
            }
            sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .expect("upstream should accept share before restart");

    tokio::time::sleep(Duration::from_secs(2)).await;

    let router = router.restart(
        &descriptor,
        &wallet_bitcoind,
        "--start-diff 0.00001 --tick-interval 1",
    );

    async_timeout(Duration::from_secs(30), async {
        loop {
            if let Ok(detail) = router.get_order(order_id).await
                && detail.status == OrderStatus::Active
                && detail.upstream.accepted_shares >= 1
            {
                break;
            }
            sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .expect("upstream order stats should survive restart");

    let status = router.get_status().await.unwrap();
    assert_eq!(
        status.downstream.totals.users, 1,
        "downstream user should survive restart"
    );
    assert_eq!(
        status.downstream.totals.workers, 1,
        "downstream worker should survive restart"
    );
}

#[tokio::test]
#[timeout(300000)]
async fn tap_spawns_orders_survives_restart_and_refunds_after_cancel() {
    let pool_bitcoind = bitcoind();
    let wallet_bitcoind = spawn_regtest();
    let descriptor = generate_descriptor();
    let funding_descriptor = generate_descriptor();
    let funding_address = fund_wallet(&wallet_bitcoind, &funding_descriptor).await;

    let pool = TestPool::spawn_with_args(&pool_bitcoind, "--start-diff 0.00001");
    let username = signet_username();

    let router = TestRouter::spawn(
        &descriptor,
        &wallet_bitcoind,
        "--start-diff 0.00001 --tick-interval 1",
    );

    let response = router
        .add_tap(&api::TapRequest {
            upstream_target: format!("{username}@{}", pool.stratum_endpoint())
                .parse()
                .unwrap(),
            kind: para::router::tap::TapKind::Bucket,
            referrer: None,
        })
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    let tap: api::TapResponse = response.json().await.unwrap();
    let tap_address = tap.payment_address.assume_checked().to_string();

    let tx1 =
        send_to_address_without_mining(&wallet_bitcoind, &funding_descriptor, &tap_address, 10_000)
            .await;
    mine_tx_to_address(&wallet_bitcoind, tx1, &funding_address).await;

    async_timeout(Duration::from_secs(30), async {
        loop {
            if let Ok(detail) = router.get_tap(tap.tap_id).await
                && detail.orders.len() == 1
            {
                break;
            }
            sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .expect("confirmed deposit should spawn first order");

    let first_id = router.get_tap(tap.tap_id).await.unwrap().orders[0];
    wait_for_status(&router, first_id, OrderStatus::Active).await;

    let first_detail = router.get_order(first_id).await.unwrap();
    assert_eq!(first_detail.tap_id, Some(tap.tap_id));
    assert_eq!(first_detail.txids, vec![tx1]);

    let router = router.restart(
        &descriptor,
        &wallet_bitcoind,
        "--start-diff 0.00001 --tick-interval 1",
    );

    let taps = router.list_taps().await.unwrap();
    assert_eq!(taps.len(), 1);
    assert_eq!(taps[0].id, tap.tap_id);
    assert_eq!(taps[0].order_count, 1);

    let response = router.cancel_tap(tap.tap_id).await.unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);

    let tx2 =
        send_to_address_without_mining(&wallet_bitcoind, &funding_descriptor, &tap_address, 12_000)
            .await;
    mine_tx_to_address(&wallet_bitcoind, tx2, &funding_address).await;

    async_timeout(Duration::from_secs(30), async {
        loop {
            if let Ok(detail) = router.get_tap(tap.tap_id).await
                && detail.orders.len() == 2
            {
                break;
            }
            sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .expect("deposit after cancel should spawn flagged cancelled order");

    let second_id = router.get_tap(tap.tap_id).await.unwrap().orders[1];
    let second_detail = router.get_order(second_id).await.unwrap();
    assert_eq!(second_detail.status, OrderStatus::Cancelled);
    assert_eq!(second_detail.review, Review::Flagged);
    assert_eq!(second_detail.txids, vec![tx2]);

    let refund_response = router
        .refund_order(second_id, &json!({ "destination": funding_address }))
        .await
        .unwrap();
    assert_eq!(refund_response.status(), StatusCode::OK);
    let refund: serde_json::Value = refund_response.json().await.unwrap();
    let outpoints = refund["outpoints"].as_array().unwrap();
    assert_eq!(outpoints.len(), 1);
    assert!(outpoints[0].as_str().unwrap().starts_with(&tx2.to_string()));
}

#[tokio::test]
#[timeout(300000)]
async fn sink_tap_lifecycle_fulfills_survives_restart_and_refunds_after_cancel() {
    let pool_bitcoind = bitcoind();
    let wallet_bitcoind = spawn_regtest();
    let descriptor = generate_descriptor();
    let funding_descriptor = generate_descriptor();
    let funding_address = fund_wallet(&wallet_bitcoind, &funding_descriptor).await;

    let pool = TestPool::spawn_with_args(&pool_bitcoind, "--start-diff 0.00001");
    let sink_pool = TestPool::spawn_with_args(&pool_bitcoind, "--start-diff 0.00001");
    let username = signet_username();
    let miner_address = fund_wallet(&wallet_bitcoind, &generate_descriptor()).await;
    let miner_username = format!("{miner_address}.miner");

    let static_sink_arg = format!("--sink-order {username}@{}", sink_pool.stratum_endpoint());
    let router_args = format!("--start-diff 0.00001 --tick-interval 1 {static_sink_arg}");
    let router = TestRouter::spawn(&descriptor, &wallet_bitcoind, router_args.as_str());

    for (path, needle) in [
        ("/", "id=orders-kind"),
        ("/taps", "id=tap-kind"),
        ("/tap/0", "id=kind"),
        ("/order/0", "id=remaining-amount-row"),
    ] {
        let html = http_client()
            .get(format!("{}{path}", router.api_endpoint()))
            .send()
            .await
            .unwrap();
        assert_eq!(html.status(), StatusCode::OK, "path: {path}");
        assert!(html.text().await.unwrap().contains(needle), "path: {path}");
    }

    let response = router
        .add_tap(&api::TapRequest {
            upstream_target: format!("{username}@{}", pool.stratum_endpoint())
                .parse()
                .unwrap(),
            kind: para::router::tap::TapKind::Sink,
            referrer: None,
        })
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    let tap: api::TapResponse = response.json().await.unwrap();
    assert_eq!(tap.kind, para::router::tap::TapKind::Sink);
    let tap_address = tap.payment_address.assume_checked().to_string();

    let sink_taps: Vec<api::TapSummary> = http_client()
        .get(format!(
            "{}/api/router/taps?kind=sink",
            router.api_endpoint()
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(sink_taps.len(), 1);
    assert_eq!(sink_taps[0].id, tap.tap_id);
    assert_eq!(sink_taps[0].kind, para::router::tap::TapKind::Sink);

    let bucket_taps: Vec<api::TapSummary> = http_client()
        .get(format!(
            "{}/api/router/taps?kind=bucket",
            router.api_endpoint()
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(bucket_taps.is_empty());

    let tx1 =
        send_to_address_without_mining(&wallet_bitcoind, &funding_descriptor, &tap_address, 10_000)
            .await;
    mine_tx_to_address(&wallet_bitcoind, tx1, &funding_address).await;

    async_timeout(Duration::from_secs(30), async {
        loop {
            if let Ok(detail) = router.get_tap(tap.tap_id).await
                && detail.orders.len() == 1
            {
                break;
            }
            sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .expect("confirmed deposit should spawn funded sink order");

    let first_id = router.get_tap(tap.tap_id).await.unwrap().orders[0];
    wait_for_status(&router, first_id, OrderStatus::Active).await;

    let first_detail = router.get_order(first_id).await.unwrap();
    assert_eq!(
        first_detail.kind,
        para::router::order::OrderKind::FundedSink
    );
    assert_eq!(first_detail.tap_id, Some(tap.tap_id));
    assert_eq!(first_detail.target_hashrate, None);
    assert_eq!(first_detail.end_height, Some(2016));
    assert_eq!(first_detail.parent_order_id, None);
    assert_eq!(
        first_detail.payment_amount,
        Some(bitcoin::Amount::from_sat(10_000))
    );
    assert_eq!(
        first_detail.remaining_amount,
        Some(bitcoin::Amount::from_sat(10_000))
    );
    assert_eq!(first_detail.txids, vec![tx1]);

    let status = router.get_status().await.unwrap();
    assert_eq!(status.used_capacity_hash_days.as_f64(), 0.0);
    assert_eq!(status.bucket_order_count, 0);

    let mut miner = CommandBuilder::new(format!(
        "miner {} --mode continuous --username {} --cpu-cores 1",
        router.stratum_endpoint(),
        miner_username,
    ))
    .spawn();

    wait_for_status(&router, first_id, OrderStatus::Fulfilled).await;

    miner.kill().unwrap();
    miner.wait().unwrap();

    let fulfilled_detail = router.get_order(first_id).await.unwrap();
    assert_eq!(fulfilled_detail.status, OrderStatus::Fulfilled);
    assert_eq!(
        fulfilled_detail.remaining_amount,
        Some(bitcoin::Amount::ZERO)
    );
    assert!(
        fulfilled_detail.upstream.delivered_hash_days
            >= fulfilled_detail.requested_hash_days.unwrap()
    );

    let fulfilled_refund = router
        .refund_order(first_id, &json!({ "destination": funding_address }))
        .await
        .unwrap();
    assert_eq!(fulfilled_refund.status(), StatusCode::UNPROCESSABLE_ENTITY);

    let router = router.restart(&descriptor, &wallet_bitcoind, router_args.as_str());

    let taps = router.list_taps().await.unwrap();
    assert_eq!(taps.len(), 1);
    assert_eq!(taps[0].id, tap.tap_id);
    assert_eq!(taps[0].kind, para::router::tap::TapKind::Sink);
    assert_eq!(taps[0].order_count, 1);

    let cold_first = router.get_order(first_id).await.unwrap();
    assert_eq!(cold_first.kind, para::router::order::OrderKind::FundedSink);
    assert_eq!(cold_first.status, OrderStatus::Fulfilled);
    assert_eq!(cold_first.remaining_amount, Some(bitcoin::Amount::ZERO));
    assert_eq!(cold_first.end_height, Some(2016));

    let response = router.cancel_tap(tap.tap_id).await.unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);

    let tx2 =
        send_to_address_without_mining(&wallet_bitcoind, &funding_descriptor, &tap_address, 12_000)
            .await;
    mine_tx_to_address(&wallet_bitcoind, tx2, &funding_address).await;

    async_timeout(Duration::from_secs(30), async {
        loop {
            if let Ok(detail) = router.get_tap(tap.tap_id).await
                && detail.orders.len() == 2
            {
                break;
            }
            sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .expect("deposit after cancel should spawn flagged cancelled sink order");

    let second_id = router.get_tap(tap.tap_id).await.unwrap().orders[1];
    let second_detail = router.get_order(second_id).await.unwrap();
    assert_eq!(second_detail.status, OrderStatus::Cancelled);
    assert_eq!(second_detail.review, Review::Flagged);
    assert_eq!(
        second_detail.remaining_amount,
        Some(bitcoin::Amount::from_sat(12_000))
    );
    assert_eq!(second_detail.txids, vec![tx2]);

    let refund_response = router
        .refund_order(second_id, &json!({ "destination": funding_address }))
        .await
        .unwrap();
    assert_eq!(refund_response.status(), StatusCode::OK);
    let refund: serde_json::Value = refund_response.json().await.unwrap();
    let outpoints = refund["outpoints"].as_array().unwrap();
    assert_eq!(outpoints.len(), 1);
    assert!(outpoints[0].as_str().unwrap().starts_with(&tx2.to_string()));
}
