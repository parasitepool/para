use super::*;

pub struct TestAccount {
    pub legacy_address: String,
    pub wrapped_segwit_address: String,
    pub native_segwit_address: String,
    pub taproot_address: String,
    pub private_key: PrivateKey,
}

impl TestAccount {
    pub fn new() -> Self {
        let secp = Secp256k1::new();
        let (secret_key, _) = secp.generate_keypair(&mut bitcoin::secp256k1::rand::thread_rng());
        let private_key = PrivateKey::new(secret_key, Network::Testnet);

        let public_key = CompressedPublicKey::from_private_key(&secp, &private_key).unwrap();
        let legacy_address = Address::p2pkh(public_key, Network::Testnet).to_string();
        let wrapped_segwit_address = Address::p2shwpkh(&public_key, Network::Testnet).to_string();
        let native_segwit_address = Address::p2wpkh(&public_key, Network::Testnet).to_string();

        let untweaked_key = UntweakedPublicKey::from(secret_key.public_key(&secp));
        let taproot_address =
            Address::p2tr(&secp, untweaked_key, None, Network::Testnet).to_string();

        Self {
            legacy_address,
            wrapped_segwit_address,
            native_segwit_address,
            taproot_address,
            private_key,
        }
    }

    fn parse_address(address: &str) -> Address {
        Address::from_str(address).unwrap().assume_checked()
    }

    pub fn sign_update(&self, address: String, ln_address: &str) -> String {
        let address = Self::parse_address(&address);
        sign_simple(&address, ln_address, &[self.private_key], None)
            .unwrap()
            .to_string()
    }

    pub fn sign_metadata(&self, address: &str, metadata: &serde_json::Value) -> String {
        let address = Self::parse_address(address);
        let message = serde_json::to_string(metadata).unwrap();
        sign_simple(&address, &message, &[self.private_key], None)
            .unwrap()
            .to_string()
    }

    pub fn sign_update_legacy(&self, ln_address: &str) -> Result<String, Error> {
        let address = Self::parse_address(&self.legacy_address);
        Ok(sign_legacy(&address, ln_address, &self.private_key)?.to_string())
    }

    pub fn sign_bip137(&self, base_flag: u8, message: &str) -> String {
        let secp = Secp256k1::new();
        let msg_hash = bitcoin::sign_message::signed_msg_hash(message);
        let secp_message = bitcoin::secp256k1::Message::from_digest(msg_hash.to_byte_array());
        let signature = secp.sign_ecdsa_recoverable(&secp_message, &self.private_key.inner);
        let (recid, compact) = signature.serialize_compact();
        let mut bytes = [0u8; 65];
        bytes[0] = base_flag + u8::try_from(recid.to_i32()).unwrap();
        bytes[1..].copy_from_slice(&compact);
        general_purpose::STANDARD.encode(bytes)
    }

    pub fn sign_p2sh_simple(&self, message: &str) -> String {
        let address = Self::parse_address(&self.wrapped_segwit_address);
        let full = sign_full(&address, message, &[self.private_key], None).unwrap();
        let witness = &full.as_transaction().unwrap().input[0].witness;
        general_purpose::STANDARD.encode(bitcoin::consensus::serialize(witness))
    }
}

#[tokio::test]
async fn account_endpoints_behind_token() {
    let server =
        TestServer::spawn_with_db_args("--api-token verysecrettoken --admin-token foo").await;
    let db_url = server.database_url().unwrap();
    setup_test_schema(db_url.clone()).await.unwrap();

    let test_account = TestAccount::new();

    let response = server
        .get_json_async_raw(&format!("/account/{}", test_account.native_segwit_address))
        .await;

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn account_not_found() {
    let server = TestServer::spawn_with_db().await;
    let db_url = server.database_url().unwrap();
    setup_test_schema(db_url.clone()).await.unwrap();

    let test_account = TestAccount::new();

    let response = server
        .get_json_async_raw(&format!("/account/{}", test_account.native_segwit_address))
        .await;

    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn account_found_after_first_time_creation() {
    let server = TestServer::spawn_with_db().await;
    let db_url = server.database_url().unwrap();
    setup_test_schema(db_url.clone()).await.unwrap();

    let test_account = TestAccount::new();
    let btc_address = test_account.native_segwit_address.clone();
    let ln_address = "lnurl0@test.gov";
    let signature = test_account.sign_update(btc_address.clone(), ln_address);

    let response: Account = server
        .post_json(
            "/account/update",
            &AccountUpdate {
                btc_address: btc_address.clone(),
                ln_address: ln_address.to_string(),
                signature,
            },
        )
        .await;

    assert_eq!(response.btc_address, btc_address);

    let account = server
        .get_json_async::<Account>(&format!("/account/{btc_address}"))
        .await;

    assert_eq!(account.btc_address, btc_address);
    assert_eq!(account.ln_address.unwrap_or_default(), "lnurl0@test.gov");
}

#[tokio::test]
async fn account_lnurl_new_account() {
    let server = TestServer::spawn_with_db().await;
    let db_url = server.database_url().unwrap();
    setup_test_schema(db_url.clone()).await.unwrap();

    let test_account = TestAccount::new();
    let btc_address = test_account.native_segwit_address.clone();
    let ln_address = "lnurl1@test.com";
    let signature = test_account.sign_update(btc_address.clone(), ln_address);

    let response: Account = server
        .post_json(
            "/account/update",
            &AccountUpdate {
                btc_address: btc_address.clone(),
                ln_address: ln_address.to_string(),
                signature,
            },
        )
        .await;

    assert_eq!(response.btc_address, btc_address);

    let account = server
        .get_json_async::<Account>(&format!("/account/{btc_address}"))
        .await;

    assert_eq!(account.btc_address, btc_address);
    assert_eq!(account.ln_address, Some("lnurl1@test.com".to_string()));
    assert_eq!(account.past_ln_addresses.len(), 0);
    assert_eq!(account.total_diff, 0);
}

#[tokio::test]
async fn account_lnurl_existing_account_first_update() {
    let server = TestServer::spawn_with_db().await;
    let db_url = server.database_url().unwrap();
    setup_test_schema(db_url.clone()).await.unwrap();

    let test_account = TestAccount::new();
    let btc_address = test_account.native_segwit_address.clone();

    let ln_address = "old_lnurl@test.com";
    let signature = test_account.sign_update(btc_address.clone(), ln_address);
    let _: Account = server
        .post_json(
            "/account/update",
            &AccountUpdate {
                btc_address: btc_address.clone(),
                ln_address: ln_address.to_string(),
                signature,
            },
        )
        .await;

    let ln_address = "new_lnurl@test.com";
    let signature = test_account.sign_update(btc_address.clone(), ln_address);
    let _: Account = server
        .post_json(
            "/account/update",
            &AccountUpdate {
                btc_address: btc_address.clone(),
                ln_address: ln_address.to_string(),
                signature,
            },
        )
        .await;

    let account = server
        .get_json_async::<Account>(&format!("/account/{btc_address}"))
        .await;

    assert_eq!(account.ln_address, Some("new_lnurl@test.com".to_string()));
    assert_eq!(account.past_ln_addresses.len(), 1);
    assert_eq!(account.past_ln_addresses[0], "old_lnurl@test.com");
}

#[tokio::test]
async fn account_lnurl_fifo_limit() {
    let server = TestServer::spawn_with_db().await;
    let db_url = server.database_url().unwrap();
    setup_test_schema(db_url.clone()).await.unwrap();

    let past_addresses = vec![
        "past9@test.com".to_string(),
        "past8@test.com".to_string(),
        "past7@test.com".to_string(),
        "past6@test.com".to_string(),
        "past5@test.com".to_string(),
        "past4@test.com".to_string(),
        "past3@test.com".to_string(),
        "past2@test.com".to_string(),
        "past1@test.com".to_string(),
        "past0@test.com".to_string(),
    ];

    insert_test_account(
        db_url.clone(),
        "user3@example.com",
        Some("current@test.com"),
        past_addresses,
        750,
    )
    .await
    .unwrap();

    let database = Database::new(db_url.clone()).await.unwrap();

    database
        .update_account_lnurl("user3@example.com", "newest@test.com")
        .await
        .unwrap();

    let account = database
        .get_account("user3@example.com")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(account.ln_address, Some("newest@test.com".to_string()));
    assert_eq!(
        account.past_ln_addresses.len(),
        10,
        "Should limit to 10 entries"
    );
    assert_eq!(account.past_ln_addresses[0], "current@test.com");
    assert_eq!(account.past_ln_addresses[9], "past1@test.com");
    assert!(
        !account
            .past_ln_addresses
            .contains(&"past0@test.com".to_string()),
        "Oldest entry should be dropped"
    );
}

#[tokio::test]
async fn account_update_endpoint_new_account_with_signature() {
    let server = TestServer::spawn_with_db().await;
    let db_url = server.database_url().unwrap();
    setup_test_schema(db_url.clone()).await.unwrap();

    let test_account = TestAccount::new();
    let ln_address = "newuser@getalby.com";
    let signature =
        test_account.sign_update(test_account.native_segwit_address.clone(), ln_address);

    let update_request = AccountUpdate {
        btc_address: test_account.native_segwit_address.clone(),
        ln_address: ln_address.to_string(),
        signature,
    };

    let response: Account = server.post_json("/account/update", &update_request).await;
    assert_eq!(response.btc_address, test_account.native_segwit_address);

    let database = Database::new(db_url.clone()).await.unwrap();
    let account = database
        .get_account(&test_account.native_segwit_address)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(account.btc_address, test_account.native_segwit_address);
    assert_eq!(account.ln_address, Some(ln_address.to_string()));
    assert_eq!(account.past_ln_addresses.len(), 0);
    assert_eq!(account.total_diff, 0);
}

#[test]
fn account_bip322_signature_formats() {
    #[track_caller]
    fn case(address: &str, signature: &str, expected: bool) {
        assert_eq!(verify_signature(address, "foo", signature), expected);
    }

    let account = TestAccount::new();
    let other_account = TestAccount::new();
    let native = TestAccount::parse_address(&account.native_segwit_address);
    let taproot = TestAccount::parse_address(&account.taproot_address);
    let wrapped = TestAccount::parse_address(&account.wrapped_segwit_address);

    let native_simple = sign_simple(&native, "foo", &[account.private_key], None).unwrap();
    case(
        &account.native_segwit_address,
        &native_simple.to_string(),
        true,
    );
    case(
        &account.native_segwit_address,
        &native_simple.to_unprefixed_base64(),
        true,
    );

    let taproot_simple = sign_simple(&taproot, "foo", &[account.private_key], None).unwrap();
    case(&account.taproot_address, &taproot_simple.to_string(), true);
    case(
        &account.taproot_address,
        &taproot_simple.to_unprefixed_base64(),
        true,
    );

    let p2sh_simple = account.sign_p2sh_simple("foo");
    case(&account.wrapped_segwit_address, &p2sh_simple, true);
    case(
        &account.wrapped_segwit_address,
        &format!("{}{}", bip322::SIMPLE_SIGNATURE_PREFIX, p2sh_simple),
        false,
    );

    let legacy_sig = account.sign_update_legacy("foo").unwrap();
    case(&account.legacy_address, &legacy_sig, true);

    let secp = Secp256k1::new();
    let mut uncompressed_key = account.private_key;
    uncompressed_key.compressed = false;
    let uncompressed_address = Address::from_script(
        &ScriptBuf::new_p2pkh(&uncompressed_key.public_key(&secp).pubkey_hash()),
        Network::Testnet,
    )
    .unwrap();
    let uncompressed_sig = sign_legacy(&uncompressed_address, "foo", &uncompressed_key)
        .unwrap()
        .to_string();
    case(&uncompressed_address.to_string(), &uncompressed_sig, true);

    case("foo", &native_simple.to_string(), false);
    case(
        &account.legacy_address,
        &other_account.sign_update_legacy("foo").unwrap(),
        false,
    );

    let native_full = sign_full(&native, "foo", &[account.private_key], None).unwrap();
    case(
        &account.native_segwit_address,
        &native_full.to_string(),
        false,
    );
    case(
        &account.native_segwit_address,
        &native_full.to_unprefixed_base64(),
        false,
    );

    let wrapped_full = sign_full(&wrapped, "foo", &[account.private_key], None).unwrap();
    case(
        &account.wrapped_segwit_address,
        &wrapped_full.to_string(),
        false,
    );
    case(
        &account.wrapped_segwit_address,
        &wrapped_full.to_unprefixed_base64(),
        false,
    );

    case(
        &account.wrapped_segwit_address,
        &account.sign_bip137(35, "foo"),
        false,
    );
    case(
        &account.native_segwit_address,
        &account.sign_bip137(39, "foo"),
        false,
    );

    let proof_input = ProofInput {
        outpoint: OutPoint::new(
            "0000000000000000000000000000000000000000000000000000000000000001"
                .parse()
                .unwrap(),
            0,
        ),
        prevout: TxOut {
            value: Amount::from_sat(10_000),
            script_pubkey: native.script_pubkey(),
        },
        prev_tx: None,
        private_keys: vec![account.private_key],
        witness_script: None,
    };
    let pof = sign_pof(&native, "foo", &[account.private_key], None, &[proof_input]).unwrap();
    case(&account.native_segwit_address, &pof.to_string(), false);
    case(
        &account.native_segwit_address,
        &pof.to_unprefixed_base64(),
        false,
    );
}

#[test]
fn account_bip322_signature_inconclusive() {
    let witness_script = ScriptBuf::from_bytes(vec![0x51]);
    let address = Address::p2wsh(&witness_script, Network::Testnet);
    let witness = Witness::from_slice(&[witness_script.as_bytes()]);
    let signature = bip322::Proof::Simple(witness).to_string();

    assert!(bip322::verify_simple(&address, "foo", &signature).is_inconclusive());
    assert!(!verify_signature(&address.to_string(), "foo", &signature));
}

#[tokio::test]
async fn test_migrate_accounts_basic() {
    let server = TestServer::spawn_with_db().await;
    let db_url = server.database_url().unwrap();
    setup_test_schema(db_url.clone()).await.unwrap();

    insert_test_remote_shares(db_url.clone(), 10, 800000)
        .await
        .unwrap();

    let database = Database::new(db_url.clone()).await.unwrap();
    let rows_affected = database.migrate_accounts().await.unwrap();

    assert_eq!(rows_affected, 10, "spoofed user count wrong");

    for i in 0..10 {
        let username = format!("user_{}", i);
        let account = database.get_account(&username).await.unwrap().unwrap();
        assert_eq!(account.btc_address, username);
        assert_eq!(
            account.ln_address,
            Some(format!("lnurl{}@test.gov", i)),
            "migration failed to build accounts table"
        );
        assert_eq!(account.total_diff, 1000 + i);
    }

    let response = server
        .get_json_async_raw(&format!("/account/{}", "user_0"))
        .await;

    assert_eq!(response.status(), StatusCode::OK);
    let account = response.json::<Account>().await.unwrap();
    assert_eq!(account.btc_address, "user_0");
    assert_eq!(account.ln_address.unwrap_or_default(), "lnurl0@test.gov");
    assert_eq!(account.total_diff, 1000);
}

#[tokio::test]
async fn account_address_type_taproot() {
    let server = TestServer::spawn_with_db().await;
    let db_url = server.database_url().unwrap();
    setup_test_schema(db_url.clone()).await.unwrap();

    let test_account = TestAccount::new();
    let ln_address = "newuser@getalby.com";
    let signature = test_account.sign_update(test_account.taproot_address.clone(), ln_address);

    let update_request = AccountUpdate {
        btc_address: test_account.taproot_address.clone(),
        ln_address: ln_address.to_string(),
        signature,
    };

    let response: Account = server.post_json("/account/update", &update_request).await;
    assert_eq!(response.btc_address, test_account.taproot_address);

    let database = Database::new(db_url.clone()).await.unwrap();
    let account = database
        .get_account(&test_account.taproot_address)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(account.btc_address, test_account.taproot_address);
    assert_eq!(account.ln_address, Some(ln_address.to_string()));
    assert_eq!(account.past_ln_addresses.len(), 0);
    assert_eq!(account.total_diff, 0);
}

#[tokio::test]
async fn account_address_type_legacy() {
    let server = TestServer::spawn_with_db().await;
    let db_url = server.database_url().unwrap();
    setup_test_schema(db_url.clone()).await.unwrap();

    let test_account = TestAccount::new();
    let ln_address = "newuser@getalby.com";
    let signature = test_account.sign_update_legacy(ln_address).unwrap();

    let update_request = AccountUpdate {
        btc_address: test_account.legacy_address.clone(),
        ln_address: ln_address.to_string(),
        signature,
    };

    let response: Account = server.post_json("/account/update", &update_request).await;
    assert_eq!(response.btc_address, test_account.legacy_address);

    let database = Database::new(db_url.clone()).await.unwrap();
    let account = database
        .get_account(&test_account.legacy_address)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(account.btc_address, test_account.legacy_address);
    assert_eq!(account.ln_address, Some(ln_address.to_string()));
    assert_eq!(account.past_ln_addresses.len(), 0);
    assert_eq!(account.total_diff, 0);
}

#[tokio::test]
async fn account_address_type_wrapped() {
    let server = TestServer::spawn_with_db().await;
    let db_url = server.database_url().unwrap();
    setup_test_schema(db_url.clone()).await.unwrap();

    let test_account = TestAccount::new();
    let ln_address = "newuser@getalby.com";
    let signature = test_account.sign_p2sh_simple(ln_address);

    let update_request = AccountUpdate {
        btc_address: test_account.wrapped_segwit_address.clone(),
        ln_address: ln_address.to_string(),
        signature,
    };

    let response: Account = server.post_json("/account/update", &update_request).await;
    assert_eq!(response.btc_address, test_account.wrapped_segwit_address);

    let database = Database::new(db_url.clone()).await.unwrap();
    let account = database
        .get_account(&test_account.wrapped_segwit_address)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(account.btc_address, test_account.wrapped_segwit_address);
    assert_eq!(account.ln_address, Some(ln_address.to_string()));
    assert_eq!(account.past_ln_addresses.len(), 0);
    assert_eq!(account.total_diff, 0);
}

#[tokio::test]
async fn account_address_type_native() {
    let server = TestServer::spawn_with_db().await;
    let db_url = server.database_url().unwrap();
    setup_test_schema(db_url.clone()).await.unwrap();

    let test_account = TestAccount::new();
    let ln_address = "newuser@getalby.com";
    let signature =
        test_account.sign_update(test_account.native_segwit_address.clone(), ln_address);

    let update_request = AccountUpdate {
        btc_address: test_account.native_segwit_address.clone(),
        ln_address: ln_address.to_string(),
        signature,
    };

    let response: Account = server.post_json("/account/update", &update_request).await;
    assert_eq!(response.btc_address, test_account.native_segwit_address);

    let database = Database::new(db_url.clone()).await.unwrap();
    let account = database
        .get_account(&test_account.native_segwit_address)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(account.btc_address, test_account.native_segwit_address);
    assert_eq!(account.ln_address, Some(ln_address.to_string()));
    assert_eq!(account.past_ln_addresses.len(), 0);
    assert_eq!(account.total_diff, 0);
}

#[tokio::test]
async fn account_signature_invalid() {
    let server = TestServer::spawn_with_db().await;
    let db_url = server.database_url().unwrap();
    setup_test_schema(db_url.clone()).await.unwrap();

    let test_account = TestAccount::new();
    let other_account = TestAccount::new();
    let ln_address = "newuser@getalby.com";

    async fn case(server: &TestServer, btc_address: &str, signature: String) {
        let response: Response = server
            .post_json_raw(
                "/account/update",
                &AccountUpdate {
                    btc_address: btc_address.to_string(),
                    ln_address: "newuser@getalby.com".to_string(),
                    signature,
                },
            )
            .await;

        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    case(
        &server,
        &test_account.native_segwit_address,
        "invalid signature".to_string(),
    )
    .await;

    case(
        &server,
        &test_account.native_segwit_address,
        other_account.sign_update(other_account.native_segwit_address.clone(), ln_address),
    )
    .await;

    case(
        &server,
        &test_account.wrapped_segwit_address,
        other_account.sign_p2sh_simple(ln_address),
    )
    .await;

    case(
        &server,
        &test_account.taproot_address,
        other_account.sign_update(other_account.taproot_address.clone(), ln_address),
    )
    .await;
}

#[tokio::test]
async fn metadata_update_allowlist() {
    let server = TestServer::spawn_with_db().await;
    let db_url = server.database_url().unwrap();
    setup_test_schema(db_url.clone()).await.unwrap();

    let test_account = TestAccount::new();
    let btc_address = test_account.native_segwit_address.clone();
    let ln_address = "foo@bar.com";
    let signature = test_account.sign_update(btc_address.clone(), ln_address);
    let _: Account = server
        .post_json(
            "/account/update",
            &AccountUpdate {
                btc_address: btc_address.clone(),
                ln_address: ln_address.to_string(),
                signature,
            },
        )
        .await;

    async fn case(
        server: &TestServer,
        account: &TestAccount,
        address: &str,
        metadata: serde_json::Value,
        expected_status: StatusCode,
    ) -> Option<Account> {
        let signature = account.sign_metadata(address, &metadata);
        let response = server
            .post_json_raw(
                "/account/metadata",
                &AccountMetadataUpdate {
                    btc_address: address.to_string(),
                    metadata,
                    signature,
                },
            )
            .await;
        assert_eq!(response.status(), expected_status);
        if expected_status == StatusCode::OK {
            Some(response.json().await.unwrap())
        } else {
            None
        }
    }

    let account = case(
        &server,
        &test_account,
        &btc_address,
        serde_json::json!({"is_private": true}),
        StatusCode::OK,
    )
    .await
    .unwrap();
    assert_eq!(account.metadata.unwrap()["is_private"], true);

    case(
        &server,
        &test_account,
        &btc_address,
        serde_json::json!({"block_count": 999999}),
        StatusCode::BAD_REQUEST,
    )
    .await;

    case(
        &server,
        &test_account,
        &btc_address,
        serde_json::json!({"highest_blockheight": 0}),
        StatusCode::BAD_REQUEST,
    )
    .await;

    case(
        &server,
        &test_account,
        &btc_address,
        serde_json::json!({"is_private": "banana"}),
        StatusCode::BAD_REQUEST,
    )
    .await;

    let account = case(
        &server,
        &test_account,
        &btc_address,
        serde_json::json!({"is_private": false, "block_count": 999999, "highest_blockheight": 0}),
        StatusCode::OK,
    )
    .await
    .unwrap();
    let metadata = account.metadata.unwrap();
    assert_eq!(metadata["is_private"], false);
    assert!(metadata.get("block_count").is_none());
    assert!(metadata.get("highest_blockheight").is_none());
}
