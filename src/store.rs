use {
    super::*,
    bdk_wallet::{ChangeSet, chain::Merge},
    redb::{
        ConcurrencyMode, Database, Durability, Key, MultimapTableHandle, ReadTransaction,
        ReadableDatabase, ReadableTable, TableDefinition, TableHandle, Value, WriteTransaction,
        backends::FileBackend,
    },
};

mod backup;
pub(crate) mod entry;

const SCHEMA_VERSION: u64 = 4;

const METADATA_KEY: u32 = 0;
const CHANGESET_KEY: u32 = 0;
const BLOCKS_KEY: u64 = 0;

const METADATA: TableDefinition<u32, &[u8]> = TableDefinition::new("METADATA");
const ORDERS: TableDefinition<u32, &[u8]> = TableDefinition::new("ORDERS");
const TAPS: TableDefinition<u32, &[u8]> = TableDefinition::new("TAPS");
const WALLET: TableDefinition<u32, &[u8]> = TableDefinition::new("WALLET");
const USERS: TableDefinition<&str, &[u8]> = TableDefinition::new("USERS");
const BLOCKS: TableDefinition<u64, &[u8]> = TableDefinition::new("BLOCKS");

#[derive(Serialize, Deserialize)]
struct Metadata {
    schema_version: u64,
    chain: Chain,
}

pub(crate) struct Store {
    db: Database,
}

impl Store {
    pub(crate) fn open(path: &Path, chain: Chain) -> Result<Self> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).with_context(|| {
                format!("failed to create store directory {}", parent.display())
            })?;
        }

        let mut builder = Database::builder();

        builder.set_concurrency_mode(ConcurrencyMode::SingleWriter);

        builder.set_repair_callback(|session| {
            warn!("redb repair {:.0}%", session.progress() * 100.0);
        });

        let db = builder
            .create(path)
            .with_context(|| format!("failed to open store database {}", path.display()))?;

        let store = Self { db };

        let mut transaction = store.db.begin_write()?;
        transaction.set_quick_repair(true);
        transaction.set_durability(Durability::Immediate)?;

        {
            let stored: Option<Metadata> = {
                let metadata = transaction.open_table(METADATA)?;
                metadata
                    .get(METADATA_KEY)?
                    .map(|value| ciborium::from_reader(value.value()).context("decode store meta"))
                    .transpose()?
            };

            match stored {
                Some(mut stored) => {
                    ensure!(
                        stored.chain == chain,
                        "store chain mismatch at {}: expected {chain}, got {}",
                        path.display(),
                        stored.chain,
                    );

                    ensure!(
                        stored.schema_version <= SCHEMA_VERSION,
                        "store schema version mismatch at {}: expected {SCHEMA_VERSION}, got {}",
                        path.display(),
                        stored.schema_version,
                    );

                    if stored.schema_version < SCHEMA_VERSION {
                        let from = stored.schema_version;
                        migrate(&transaction, &mut stored, path)?;
                        let mut metadata = transaction.open_table(METADATA)?;
                        write_metadata(&mut metadata, &stored)?;
                        info!(
                            "Migrated store {} from schema version {from} to {}",
                            path.display(),
                            stored.schema_version,
                        );
                    }
                }
                None => {
                    let mut metadata = transaction.open_table(METADATA)?;
                    write_metadata(
                        &mut metadata,
                        &Metadata {
                            schema_version: SCHEMA_VERSION,
                            chain,
                        },
                    )?;
                }
            }

            transaction.open_table(ORDERS)?;
            transaction.open_table(TAPS)?;
            transaction.open_table(WALLET)?;
            transaction.open_table(USERS)?;
            transaction.open_table(BLOCKS)?;
        }

        transaction.commit()?;

        Ok(store)
    }

    pub(crate) fn read_wallet_changeset(&self) -> Result<ChangeSet> {
        let transaction = self.db.begin_read()?;
        let table = transaction.open_table(WALLET)?;

        table
            .get(CHANGESET_KEY)?
            .map(|value| ciborium::from_reader(value.value()).context("decode wallet state"))
            .transpose()
            .map(|changeset| changeset.unwrap_or_default())
    }

    pub(crate) fn begin(&self) -> Result<WriteTxn> {
        let mut inner = self.db.begin_write()?;
        inner.set_quick_repair(true);
        inner.set_durability(Durability::Immediate)?;

        Ok(WriteTxn { inner })
    }

    pub(crate) fn persist_wallet_delta(&self, wallet_delta: &ChangeSet) -> Result {
        if wallet_delta.is_empty() {
            return Ok(());
        }

        let txn = self.begin()?;
        txn.merge_wallet(wallet_delta)?;

        txn.commit()
    }

    pub(crate) fn read_orders(&self) -> Result<Vec<(u32, entry::OrderEntry)>> {
        let transaction = self.db.begin_read()?;
        let table = transaction.open_table(ORDERS)?;
        let mut orders = Vec::new();

        for item in table.iter()? {
            let (id, value) = item?;
            let id = id.value();
            orders.push((
                id,
                ciborium::from_reader(value.value())
                    .with_context(|| format!("decode order {id}"))?,
            ));
        }

        Ok(orders)
    }

    pub(crate) fn read_taps(&self) -> Result<Vec<(u32, entry::TapEntry)>> {
        let transaction = self.db.begin_read()?;
        let table = transaction.open_table(TAPS)?;
        let mut taps = Vec::new();

        for item in table.iter()? {
            let (id, value) = item?;
            let id = id.value();
            taps.push((
                id,
                ciborium::from_reader(value.value()).with_context(|| format!("decode tap {id}"))?,
            ));
        }

        Ok(taps)
    }

    #[cfg(test)]
    pub(crate) fn read_tap(&self, id: u32) -> Result<Option<entry::TapEntry>> {
        let transaction = self.db.begin_read()?;
        let table = transaction.open_table(TAPS)?;

        table
            .get(id)?
            .map(|value| {
                ciborium::from_reader(value.value()).with_context(|| format!("decode tap {id}"))
            })
            .transpose()
    }

    #[cfg(test)]
    pub(crate) fn read_order(&self, id: u32) -> Result<Option<entry::OrderEntry>> {
        let transaction = self.db.begin_read()?;
        let table = transaction.open_table(ORDERS)?;

        table
            .get(id)?
            .map(|value| {
                ciborium::from_reader(value.value()).with_context(|| format!("decode order {id}"))
            })
            .transpose()
    }

    pub(crate) fn read_users(&self) -> Result<Vec<(Address, entry::UserEntry)>> {
        let transaction = self.db.begin_read()?;
        let table = transaction.open_table(USERS)?;
        let mut users = Vec::new();

        for item in table.iter()? {
            let (key, value) = item?;

            let address = Address::from_str(key.value())
                .context("decode user address")?
                .assume_checked();

            let entry: entry::UserEntry =
                ciborium::from_reader(value.value()).context("decode user")?;

            users.push((address, entry));
        }

        Ok(users)
    }

    pub(crate) fn read_blocks(&self) -> Result<Vec<BlockHash>> {
        let transaction = self.db.begin_read()?;
        let table = transaction.open_table(BLOCKS)?;

        table
            .get(BLOCKS_KEY)?
            .map(|value| ciborium::from_reader(value.value()).context("decode blocks"))
            .transpose()
            .map(|blocks| blocks.unwrap_or_default())
    }
}

pub(crate) struct WriteTxn {
    inner: WriteTransaction,
}

impl WriteTxn {
    pub(crate) fn insert_order(&self, id: u32, order: &entry::OrderEntry) -> Result {
        let mut table = self.inner.open_table(ORDERS)?;
        let mut bytes = Vec::with_capacity(2048);

        ciborium::into_writer(order, &mut bytes).with_context(|| format!("encode order {id}"))?;
        table.insert(id, bytes.as_slice())?;

        Ok(())
    }

    pub(crate) fn insert_tap(&self, id: u32, tap: &entry::TapEntry) -> Result {
        let mut table = self.inner.open_table(TAPS)?;
        let mut bytes = Vec::with_capacity(512);

        ciborium::into_writer(tap, &mut bytes).with_context(|| format!("encode tap {id}"))?;
        table.insert(id, bytes.as_slice())?;

        Ok(())
    }

    pub(crate) fn merge_wallet(&self, wallet_delta: &ChangeSet) -> Result {
        if wallet_delta.is_empty() {
            return Ok(());
        }

        let mut table = self.inner.open_table(WALLET)?;

        let mut merged: ChangeSet = table
            .get(CHANGESET_KEY)?
            .map(|value| ciborium::from_reader(value.value()).context("decode wallet state"))
            .transpose()?
            .unwrap_or_default();

        merged.merge(wallet_delta.clone());

        let mut bytes = Vec::with_capacity(2048);
        ciborium::into_writer(&merged, &mut bytes).context("encode wallet state")?;
        table.insert(CHANGESET_KEY, bytes.as_slice())?;

        Ok(())
    }

    pub(crate) fn upsert_user(&self, address: &Address, entry: &entry::UserEntry) -> Result {
        let mut table = self.inner.open_table(USERS)?;
        let mut bytes = Vec::with_capacity(2048);

        ciborium::into_writer(entry, &mut bytes)
            .with_context(|| format!("encode user {address}"))?;
        table.insert(address.to_string().as_str(), bytes.as_slice())?;

        Ok(())
    }

    pub(crate) fn write_blocks(&self, blocks: &[BlockHash]) -> Result {
        let mut table = self.inner.open_table(BLOCKS)?;
        let mut bytes = Vec::with_capacity(blocks.len() * 34);

        ciborium::into_writer(&blocks, &mut bytes).context("encode blocks")?;
        table.insert(BLOCKS_KEY, bytes.as_slice())?;

        Ok(())
    }

    pub(crate) fn commit(self) -> Result {
        Ok(self.inner.commit()?)
    }
}

fn write_metadata(table: &mut redb::Table<u32, &[u8]>, metadata: &Metadata) -> Result {
    let mut bytes = Vec::with_capacity(32);
    ciborium::into_writer(metadata, &mut bytes).context("encode store meta")?;
    table.insert(METADATA_KEY, bytes.as_slice())?;
    Ok(())
}

fn migrate(transaction: &WriteTransaction, metadata: &mut Metadata, path: &Path) -> Result {
    while metadata.schema_version < SCHEMA_VERSION {
        match metadata.schema_version {
            3 => {
                transaction.open_table(TAPS)?;
                metadata.schema_version = 4;
            }
            version => {
                bail!(
                    "store schema version mismatch at {}: expected {SCHEMA_VERSION}, got {version}",
                    path.display(),
                );
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use {
        super::*,
        crate::router::order::OrderStatus,
        bdk_wallet::chain::{local_chain, tx_graph},
    };

    fn temporary_store(chain: Chain) -> (tempfile::TempDir, Store) {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(&directory.path().join("test.redb"), chain).unwrap();
        (directory, store)
    }

    fn txid(byte: u8) -> Txid {
        Txid::from_byte_array([byte; 32])
    }

    fn block_hash(byte: u8) -> BlockHash {
        BlockHash::from_byte_array([byte; 32])
    }

    fn network_changeset(network: Network) -> ChangeSet {
        ChangeSet {
            network: Some(network),
            ..Default::default()
        }
    }

    fn wallet_state_exists(store: &Store) -> bool {
        let transaction = store.db.begin_read().unwrap();
        let table = transaction.open_table(WALLET).unwrap();
        table.get(CHANGESET_KEY).unwrap().is_some()
    }

    fn metadata_entry_count(store: &Store) -> usize {
        let transaction = store.db.begin_read().unwrap();
        let table = transaction.open_table(METADATA).unwrap();
        table.iter().unwrap().count()
    }

    fn wallet_entry_count(store: &Store) -> usize {
        let transaction = store.db.begin_read().unwrap();
        let table = transaction.open_table(WALLET).unwrap();
        table.iter().unwrap().count()
    }

    fn order_entry_count(store: &Store) -> usize {
        let transaction = store.db.begin_read().unwrap();
        let table = transaction.open_table(ORDERS).unwrap();
        table.iter().unwrap().count()
    }

    pub(super) fn test_order_entry(status: OrderStatus) -> entry::OrderEntry {
        let now = Instant::now();
        let mut stats = Stats::new();
        stats.record_accepted(Difficulty::from(100.0), Difficulty::from(200.0), now);

        entry::OrderEntry {
            status,
            review: Review::Clean,
            upstream_target: "tb1qkrrl75qekv9ree0g2qt49j8vdynsvlc4kuctrc.worker@bar:3333"
                .parse()
                .unwrap(),
            bucket: Some(entry::BucketEntry {
                target: HashDays::new(10.0).unwrap(),
                hash_rate: None,
                address: "tb1qkrrl75qekv9ree0g2qt49j8vdynsvlc4kuctrc"
                    .parse::<Address<NetworkUnchecked>>()
                    .unwrap(),
                derivation_index: 3,
                amount_sat: 1_000,
                created_at_height: 42,
                outpoint: None,
                tap_id: None,
            }),
            sink: None,
            referrer: None,
            created_at_secs: crate::epoch::instant_to_epoch_secs(now, now),
            stats: stats.to_entry(now),
        }
    }

    #[test]
    fn empty_read_returns_default() {
        let (_directory, store) = temporary_store(Chain::Regtest);

        assert_eq!(store.read_wallet_changeset().unwrap(), ChangeSet::default());
        assert_eq!(store.read_orders().unwrap().len(), 0);
        assert_eq!(order_entry_count(&store), 0);
    }

    #[test]
    fn persist_then_read_round_trips() {
        let (_directory, store) = temporary_store(Chain::Regtest);
        let changeset = network_changeset(Network::Regtest);

        let txn = store.begin().unwrap();
        txn.merge_wallet(&changeset).unwrap();
        txn.commit().unwrap();

        assert_eq!(store.read_wallet_changeset().unwrap(), changeset);
    }

    #[test]
    fn snapshot_persists_wallet_and_upserts_orders() {
        let (_directory, store) = temporary_store(Chain::Regtest);
        let changeset = network_changeset(Network::Regtest);

        let txn = store.begin().unwrap();
        txn.insert_order(7, &test_order_entry(OrderStatus::Active))
            .unwrap();
        txn.merge_wallet(&changeset).unwrap();
        txn.commit().unwrap();

        assert_eq!(store.read_wallet_changeset().unwrap(), changeset);
        let orders = store.read_orders().unwrap();
        assert_eq!(orders.len(), 1);
        assert_eq!(orders[0].0, 7);
        assert_eq!(orders[0].1.status, OrderStatus::Active);

        let txn = store.begin().unwrap();
        txn.insert_order(7, &test_order_entry(OrderStatus::Fulfilled))
            .unwrap();
        txn.insert_order(8, &test_order_entry(OrderStatus::Pending))
            .unwrap();
        txn.commit().unwrap();

        let orders = store.read_orders().unwrap();
        assert_eq!(orders.len(), 2);
        assert_eq!(orders[0].1.status, OrderStatus::Fulfilled);
        assert_eq!(orders[1].0, 8);

        assert_eq!(
            store.read_order(7).unwrap().unwrap().status,
            OrderStatus::Fulfilled
        );
        assert!(store.read_order(9).unwrap().is_none());
    }

    #[test]
    fn wallet_delta_does_not_replace_orders() {
        let (_directory, store) = temporary_store(Chain::Regtest);

        let txn = store.begin().unwrap();
        txn.insert_order(7, &test_order_entry(OrderStatus::Active))
            .unwrap();
        txn.commit().unwrap();

        store
            .persist_wallet_delta(&network_changeset(Network::Regtest))
            .unwrap();

        let orders = store.read_orders().unwrap();
        assert_eq!(orders.len(), 1);
        assert_eq!(orders[0].0, 7);
        assert_eq!(orders[0].1.status, OrderStatus::Active);
    }

    #[test]
    fn insert_order_appends_without_clearing() {
        let (_directory, store) = temporary_store(Chain::Regtest);

        let txn = store.begin().unwrap();
        txn.insert_order(7, &test_order_entry(OrderStatus::Active))
            .unwrap();
        txn.commit().unwrap();

        let txn = store.begin().unwrap();
        txn.insert_order(8, &test_order_entry(OrderStatus::Pending))
            .unwrap();
        txn.merge_wallet(&network_changeset(Network::Regtest))
            .unwrap();
        txn.commit().unwrap();

        assert_eq!(
            store.read_wallet_changeset().unwrap().network,
            Some(Network::Regtest)
        );

        let orders = store.read_orders().unwrap();
        assert_eq!(orders.len(), 2);
        assert_eq!(orders[0].0, 7);
        assert_eq!(orders[1].0, 8);
    }

    #[test]
    fn persist_empty_is_noop() {
        let (_directory, store) = temporary_store(Chain::Regtest);

        let txn = store.begin().unwrap();
        txn.merge_wallet(&ChangeSet::default()).unwrap();
        txn.commit().unwrap();

        assert!(!wallet_state_exists(&store));
        assert_eq!(store.read_wallet_changeset().unwrap(), ChangeSet::default());
    }

    #[test]
    fn multiple_persists_read_back_merged_state() {
        let (_directory, store) = temporary_store(Chain::Regtest);
        let deltas = [
            network_changeset(Network::Regtest),
            ChangeSet {
                local_chain: local_chain::ChangeSet {
                    blocks: [(0, Some(block_hash(0)))].into(),
                },
                ..Default::default()
            },
            ChangeSet {
                tx_graph: tx_graph::ChangeSet {
                    first_seen: [(txid(1), 1_000)].into(),
                    last_seen: [(txid(1), 2_000)].into(),
                    ..Default::default()
                },
                ..Default::default()
            },
        ];

        let mut expected = ChangeSet::default();
        for delta in deltas {
            let txn = store.begin().unwrap();
            txn.merge_wallet(&delta).unwrap();
            txn.commit().unwrap();
            expected.merge(delta);
        }

        assert_eq!(metadata_entry_count(&store), 1);
        assert_eq!(wallet_entry_count(&store), 1);
        assert_eq!(store.read_wallet_changeset().unwrap(), expected);
    }

    #[test]
    fn tx_graph_timestamps_invariants() {
        let (_directory, store) = temporary_store(Chain::Regtest);
        let txid = txid(42);
        let delta_a = ChangeSet {
            tx_graph: tx_graph::ChangeSet {
                first_seen: [(txid, 1_000)].into(),
                last_seen: [(txid, 2_000)].into(),
                ..Default::default()
            },
            ..Default::default()
        };
        let delta_b = ChangeSet {
            tx_graph: tx_graph::ChangeSet {
                first_seen: [(txid, 900)].into(),
                last_seen: [(txid, 2_100)].into(),
                ..Default::default()
            },
            ..Default::default()
        };

        let txn = store.begin().unwrap();
        txn.merge_wallet(&delta_a).unwrap();
        txn.commit().unwrap();

        let txn = store.begin().unwrap();
        txn.merge_wallet(&delta_b).unwrap();
        txn.commit().unwrap();

        let merged = store.read_wallet_changeset().unwrap();
        assert_eq!(merged.tx_graph.first_seen.get(&txid), Some(&900));
        assert_eq!(merged.tx_graph.last_seen.get(&txid), Some(&2_100));
    }

    #[test]
    fn upsert_user_overwrites() {
        let (_directory, store) = temporary_store(Chain::Regtest);

        let address = "tb1qkrrl75qekv9ree0g2qt49j8vdynsvlc4kuctrc"
            .parse::<Address<NetworkUnchecked>>()
            .unwrap()
            .assume_checked();

        let txn = store.begin().unwrap();
        txn.upsert_user(
            &address,
            &entry::UserEntry {
                authorized_secs: 7,
                workers: Vec::new(),
            },
        )
        .unwrap();
        txn.commit().unwrap();

        assert_eq!(store.read_users().unwrap().len(), 1);

        let txn = store.begin().unwrap();
        txn.upsert_user(
            &address,
            &entry::UserEntry {
                authorized_secs: 8,
                workers: Vec::new(),
            },
        )
        .unwrap();
        txn.commit().unwrap();

        let users = store.read_users().unwrap();
        assert_eq!(users.len(), 1);
        assert_eq!(users[0].1.authorized_secs, 8);
    }

    #[test]
    fn schema_version_mismatch_rejected() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("test.redb");

        let db = Database::create(&path).unwrap();
        let transaction = db.begin_write().unwrap();
        {
            let mut table = transaction.open_table(METADATA).unwrap();
            let mut bytes = Vec::with_capacity(32);
            ciborium::into_writer(
                &Metadata {
                    schema_version: SCHEMA_VERSION + 1,
                    chain: Chain::Regtest,
                },
                &mut bytes,
            )
            .unwrap();
            table.insert(METADATA_KEY, bytes.as_slice()).unwrap();
        }
        transaction.commit().unwrap();
        drop(db);

        let error = match Store::open(&path, Chain::Regtest) {
            Ok(_) => panic!("schema version mismatch should fail"),
            Err(error) => error,
        };

        assert!(error.to_string().contains("schema version mismatch"));
    }

    #[test]
    fn chain_mismatch_rejected() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("test.redb");

        let db = Database::create(&path).unwrap();
        let transaction = db.begin_write().unwrap();
        {
            let mut table = transaction.open_table(METADATA).unwrap();
            let mut bytes = Vec::with_capacity(32);
            ciborium::into_writer(
                &Metadata {
                    schema_version: SCHEMA_VERSION,
                    chain: Chain::Regtest,
                },
                &mut bytes,
            )
            .unwrap();
            table.insert(METADATA_KEY, bytes.as_slice()).unwrap();
        }
        transaction.commit().unwrap();
        drop(db);

        let error = match Store::open(&path, Chain::Signet) {
            Ok(_) => panic!("chain mismatch should fail"),
            Err(error) => error,
        };

        assert!(error.to_string().contains("chain mismatch"));
    }

    pub(super) fn test_tap_entry(status: TapStatus) -> entry::TapEntry {
        let now = Instant::now();

        entry::TapEntry {
            status,
            kind: TapKind::Bucket,
            upstream_target: "tb1qkrrl75qekv9ree0g2qt49j8vdynsvlc4kuctrc.foo@bar:3333"
                .parse()
                .unwrap(),
            address: "tb1qkrrl75qekv9ree0g2qt49j8vdynsvlc4kuctrc"
                .parse::<Address<NetworkUnchecked>>()
                .unwrap(),
            derivation_index: 5,
            referrer: None,
            created_at_secs: crate::epoch::instant_to_epoch_secs(now, now),
            created_at_height: 42,
            processed_outpoints: BTreeMap::new(),
            rollover_orders: Vec::new(),
        }
    }

    #[test]
    fn reopen_persists_state() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("test.redb");
        let changeset = network_changeset(Network::Regtest);

        {
            let store = Store::open(&path, Chain::Regtest).unwrap();
            let txn = store.begin().unwrap();
            txn.merge_wallet(&changeset).unwrap();
            txn.insert_tap(0, &test_tap_entry(TapStatus::Active))
                .unwrap();
            txn.commit().unwrap();
        }

        let store = Store::open(&path, Chain::Regtest).unwrap();

        assert_eq!(store.read_wallet_changeset().unwrap(), changeset);
        assert_eq!(store.read_taps().unwrap().len(), 1);
        assert_eq!(
            store.read_tap(0).unwrap().unwrap().status,
            TapStatus::Active
        );
    }

    #[test]
    fn migrates_v3_store_to_v4() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("test.redb");

        {
            let db = Database::create(&path).unwrap();
            let txn = db.begin_write().unwrap();
            {
                let mut metadata = txn.open_table(METADATA).unwrap();
                write_metadata(
                    &mut metadata,
                    &Metadata {
                        schema_version: 3,
                        chain: Chain::Regtest,
                    },
                )
                .unwrap();

                let mut orders = txn.open_table(ORDERS).unwrap();
                let mut bytes = Vec::new();
                ciborium::into_writer(&test_order_entry(OrderStatus::Active), &mut bytes).unwrap();
                orders.insert(7, bytes.as_slice()).unwrap();

                txn.open_table(WALLET).unwrap();
                txn.open_table(USERS).unwrap();
                txn.open_table(BLOCKS).unwrap();
            }
            txn.commit().unwrap();
        }

        let store = Store::open(&path, Chain::Regtest).unwrap();

        let read_txn = store.db.begin_read().unwrap();
        let meta_table = read_txn.open_table(METADATA).unwrap();
        let meta: Metadata =
            ciborium::from_reader(meta_table.get(METADATA_KEY).unwrap().unwrap().value()).unwrap();
        assert_eq!(meta.schema_version, SCHEMA_VERSION);
        drop(meta_table);
        drop(read_txn);

        assert_eq!(
            store.read_order(7).unwrap().unwrap().status,
            OrderStatus::Active
        );
        assert!(store.read_taps().unwrap().is_empty());

        let txn = store.begin().unwrap();
        txn.insert_tap(0, &test_tap_entry(TapStatus::Active))
            .unwrap();
        txn.commit().unwrap();

        assert_eq!(store.read_taps().unwrap().len(), 1);
    }

    #[test]
    fn unsupported_old_schema_version_rejected() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("test.redb");

        let db = Database::create(&path).unwrap();
        let txn = db.begin_write().unwrap();
        {
            let mut metadata = txn.open_table(METADATA).unwrap();
            write_metadata(
                &mut metadata,
                &Metadata {
                    schema_version: 2,
                    chain: Chain::Regtest,
                },
            )
            .unwrap();
        }
        txn.commit().unwrap();
        drop(db);

        let error = match Store::open(&path, Chain::Regtest) {
            Ok(_) => panic!("unsupported schema version should fail"),
            Err(error) => error,
        };

        assert!(error.to_string().contains("schema version mismatch"));
    }
}
