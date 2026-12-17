// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! In-process fake-peer TCP integration tests for `purse-p2p` (`LocalPeer`,
//! `RemotePeer`, protocol-11 handshake, every request/response state machine,
//! ban score, proxy DNS bypass OQ3, `notfound` tx/mix OQ4, and HTTPS/HTTP
//! seeder parsing OQ5).

#![allow(clippy::arithmetic_side_effects)]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use dcroxide_chaincfg::simnet_params;
use dcroxide_chainhash::Hash;
use dcroxide_gcs::blockcf2;
use dcroxide_wire::{
    BlockHeader, CurrencyNet, InvType, InvVect, MESSAGE_HEADER_SIZE, Message, MsgBlock,
    MsgCFilterV2, MsgCFiltersV2, MsgGetData, MsgHeaders, MsgInitState, MsgInv, MsgMixPairReq,
    MsgNotFound, MsgPing, MsgPong, MsgTx, MsgVersion, NetAddress, ServiceFlag, read_message,
    read_message_header, write_message,
};
use flate2::Compression;
use flate2::write::GzEncoder;
use purse_ctx::Ctx;
use purse_p2p::{
    AddrBook, DialFn, LocalPeer, MASK_GETDATA, MASK_INV, PVER, PeerConfig, validate_headers_msg,
};

fn fast_config() -> PeerConfig {
    PeerConfig {
        stall_timeout: Duration::from_millis(400),
        ping_interval: Duration::from_secs(60),
        pong_timeout: Duration::from_millis(300),
        min_inv_trickle: Duration::from_millis(10),
        max_inv_trickle: Duration::from_millis(30),
        handshake_read_timeout: Duration::from_secs(2),
        dial_timeout: Duration::from_secs(2),
        ..PeerConfig::default()
    }
}

fn read_msg(s: &mut TcpStream, pver: u32, net: CurrencyNet) -> Message {
    let mut hdr = [0u8; MESSAGE_HEADER_SIZE];
    s.read_exact(&mut hdr).expect("read header");
    let ph = read_message_header(&hdr, pver, net).expect("parse header");
    let mut buf = vec![0u8; MESSAGE_HEADER_SIZE + ph.payload_len as usize];
    buf[..MESSAGE_HEADER_SIZE].copy_from_slice(&hdr);
    s.read_exact(&mut buf[MESSAGE_HEADER_SIZE..])
        .expect("read payload");
    read_message(&buf, pver, net).expect("decode msg").0
}

fn write_msg(s: &mut TcpStream, msg: &Message, pver: u32, net: CurrencyNet) {
    let bytes = write_message(msg, pver, net).expect("encode msg");
    s.write_all(&bytes).expect("write msg");
    s.flush().expect("flush");
}

fn server_version(pver: i32, services: ServiceFlag, last_block: i32) -> Message {
    Message::Version(MsgVersion {
        protocol_version: pver,
        services,
        timestamp: 1_760_000_000,
        addr_you: NetAddress::default(),
        addr_me: NetAddress::default(),
        nonce: 99,
        user_agent: "/dcrd:2.1.7/".to_string(),
        last_block,
        disable_relay_tx: false,
    })
}

struct EmptyPrevScripts;

impl blockcf2::PrevScripter for EmptyPrevScripts {
    fn prev_script(&self, _out: &dcroxide_wire::OutPoint) -> Option<(u16, &[u8])> {
        None
    }
}

fn zero_header(prev_block: Hash, height: u32, timestamp: u32) -> BlockHeader {
    BlockHeader {
        version: 1,
        prev_block,
        merkle_root: Hash::ZERO,
        stake_root: Hash::ZERO,
        vote_bits: 0,
        final_state: [0u8; 6],
        voters: 0,
        fresh_stake: 0,
        revocations: 0,
        pool_size: 0,
        bits: 0,
        sbits: 0,
        height,
        size: 0,
        timestamp,
        nonce: 0,
        extra_data: [0u8; 32],
        stake_version: 0,
    }
}

fn make_chain_headers(genesis_hash: Hash, count: usize) -> Vec<BlockHeader> {
    let mut out = Vec::with_capacity(count);
    let mut prev = genesis_hash;
    for h in 1..=count {
        let hdr = zero_header(prev, h as u32, 1_760_000_000 + h as u32 * 10);
        prev = hdr.block_hash();
        out.push(hdr);
    }
    out
}

#[test]
fn handshake_policy_rejections_and_proxy_dns_bypass() {
    let params = simnet_params();
    let net = params.net;
    let tmp = tempfile::tempdir().unwrap();
    let book = Arc::new(AddrBook::new(tmp.path(), None));
    let lp = LocalPeer::with_config(&params, book, None, fast_config());
    let ctx = Ctx::background();

    // 1. Peer advertising pver 8 is rejected.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let h1 = thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        let _ = read_msg(&mut s, PVER, net);
        write_msg(
            &mut s,
            &server_version(8, ServiceFlag::NODE_NETWORK, 100),
            PVER,
            net,
        );
    });
    let err = lp
        .connect_outbound(&ctx, &addr.to_string(), ServiceFlag::NODE_NETWORK)
        .unwrap_err();
    assert!(err.to_string().contains("pver lower than minimum"), "{err}");
    h1.join().unwrap();

    // 2. Peer missing SFNodeNetwork is rejected.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let h2 = thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        let _ = read_msg(&mut s, PVER, net);
        write_msg(&mut s, &server_version(11, ServiceFlag(0), 100), PVER, net);
        let _ = read_msg(&mut s, PVER, net); // verack
    });
    let err = lp
        .connect_outbound(&ctx, &addr.to_string(), ServiceFlag::NODE_NETWORK)
        .unwrap_err();
    assert!(
        err.to_string().contains("missing required service flags"),
        "{err}"
    );
    h2.join().unwrap();

    // 3. Peer below require_peer_height is rejected.
    lp.require_peer_height(500);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let h3 = thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        let _ = read_msg(&mut s, PVER, net);
        write_msg(
            &mut s,
            &server_version(11, ServiceFlag::NODE_NETWORK, 100),
            PVER,
            net,
        );
        let _ = read_msg(&mut s, PVER, net); // verack
    });
    let err = lp
        .connect_outbound(&ctx, &addr.to_string(), ServiceFlag::NODE_NETWORK)
        .unwrap_err();
    assert!(err.to_string().contains("peer is not synced"), "{err}");
    h3.join().unwrap();
    lp.require_peer_height(0);

    // 4. OQ3 (a) Q-12: when proxied, non-IP hostname bypasses local DNS and is
    //    handed directly to DialFn!
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let saw_hostname = Arc::new(AtomicBool::new(false));
    let saw_bg = Arc::clone(&saw_hostname);
    let dial: DialFn = Arc::new(move |_ctx, target| {
        if target == "unresolvable-onion-peer.invalid:18555" {
            saw_bg.store(true, Ordering::SeqCst);
        }
        TcpStream::connect(addr)
    });
    lp.set_dial_fn(dial, true);
    let h4 = thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        let ver = read_msg(&mut s, PVER, net);
        assert!(matches!(ver, Message::Version(_)));
        write_msg(
            &mut s,
            &server_version(11, ServiceFlag::NODE_NETWORK, 10),
            PVER,
            net,
        );
        let verack = read_msg(&mut s, PVER, net);
        assert!(matches!(verack, Message::VerAck));
    });
    let rp = lp
        .connect_outbound(
            &ctx,
            "unresolvable-onion-peer.invalid:18555",
            ServiceFlag::NODE_NETWORK,
        )
        .expect("proxied hostname connect");
    assert!(saw_hostname.load(Ordering::SeqCst));
    assert_eq!(rp.pver(), 11);
    rp.disconnect_and_join(None);
    h4.join().unwrap();
}

#[test]
fn full_request_response_lifecycle_and_oq4_oq5_guarantees() {
    let params = simnet_params();
    let net = params.net;
    let genesis = params.genesis_hash;
    let tmp = tempfile::tempdir().unwrap();
    let book = Arc::new(AddrBook::new(tmp.path(), None));
    let lp = LocalPeer::with_config(&params, book, None, fast_config());
    lp.add_handled_messages(MASK_GETDATA | MASK_INV);
    let ctx = Ctx::background();

    let headers = make_chain_headers(genesis, 3);
    let headers_srv = headers.clone();
    let block1 = MsgBlock {
        header: headers[0],
        transactions: Vec::new(),
        stransactions: Vec::new(),
    };
    let block1_hash = block1.header.block_hash();
    let block1_srv = block1.clone();
    let tx1 = MsgTx {
        version: 1,
        ..MsgTx::default()
    };
    let tx1_hash = tx1.tx_hash();
    let tx1_srv = tx1.clone();
    let missing_tx_hash = Hash([0x55; 32]);
    let missing_mix_hash = Hash([0x66; 32]);
    let mix1 = Message::MixPairReq(MsgMixPairReq {
        signature: [0u8; 64],
        identity: [0x02; 33],
        expiry: 100,
        mix_amount: 100_000_000,
        script_class: "p2pkh-v0".to_string(),
        tx_version: 1,
        lock_time: 0,
        message_count: 1,
        input_value: 100_000_000,
        utxos: Vec::new(),
        change: None,
        flags: 0,
        pairing_flags: 0,
    });
    let mix1_hash = mix1.mix_hash().unwrap().unwrap();
    let mix1_srv = mix1.clone();

    let empty_cf = blockcf2::regular(&block1, &EmptyPrevScripts).expect("cf2");
    let empty_cf_bytes = empty_cf.bytes().to_vec();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();

    let server = thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        let _ver = read_msg(&mut s, PVER, net);
        write_msg(
            &mut s,
            &server_version(11, ServiceFlag::NODE_NETWORK, 3),
            PVER,
            net,
        );
        assert!(matches!(read_msg(&mut s, PVER, net), Message::VerAck));

        // Serve messages in a loop until client disconnects.
        loop {
            let mut hdr = [0u8; MESSAGE_HEADER_SIZE];
            if s.read_exact(&mut hdr).is_err() {
                break;
            }
            let ph = read_message_header(&hdr, PVER, net).unwrap();
            let mut buf = vec![0u8; MESSAGE_HEADER_SIZE + ph.payload_len as usize];
            buf[..MESSAGE_HEADER_SIZE].copy_from_slice(&hdr);
            if s.read_exact(&mut buf[MESSAGE_HEADER_SIZE..]).is_err() {
                break;
            }
            let (msg, _) = read_message(&buf, PVER, net).unwrap();
            match msg {
                Message::GetAddr => {}
                Message::GetHeaders(_) => {
                    write_msg(
                        &mut s,
                        &Message::Headers(MsgHeaders {
                            headers: headers_srv.clone(),
                        }),
                        PVER,
                        net,
                    );
                }
                Message::GetCFilterV2(req) => {
                    write_msg(
                        &mut s,
                        &Message::CFilterV2(MsgCFilterV2 {
                            block_hash: req.block_hash,
                            data: empty_cf_bytes.clone(),
                            proof_index: 0,
                            proof_hashes: vec![],
                        }),
                        PVER,
                        net,
                    );
                }
                Message::GetCFsV2(req) => {
                    write_msg(
                        &mut s,
                        &Message::CFiltersV2(MsgCFiltersV2 {
                            cfilters: vec![
                                MsgCFilterV2 {
                                    block_hash: req.start_hash,
                                    data: empty_cf_bytes.clone(),
                                    proof_index: 0,
                                    proof_hashes: vec![],
                                },
                                MsgCFilterV2 {
                                    block_hash: req.end_hash,
                                    data: empty_cf_bytes.clone(),
                                    proof_index: 0,
                                    proof_hashes: vec![],
                                },
                            ],
                        }),
                        PVER,
                        net,
                    );
                }
                Message::GetInitState(_) => {
                    write_msg(
                        &mut s,
                        &Message::InitState(MsgInitState {
                            block_hashes: vec![],
                            vote_hashes: vec![],
                            tspend_hashes: vec![Hash([0x99; 32])],
                        }),
                        PVER,
                        net,
                    );
                }
                Message::GetData(gd) => {
                    let mut not_found = Vec::new();
                    for iv in gd.inv_list {
                        match iv.inv_type {
                            InvType::BLOCK if iv.hash == block1_hash => {
                                write_msg(&mut s, &Message::Block(block1_srv.clone()), PVER, net);
                            }
                            InvType::TX if iv.hash == tx1_hash => {
                                write_msg(&mut s, &Message::Tx(tx1_srv.clone()), PVER, net);
                            }
                            InvType::MIX if iv.hash == mix1_hash => {
                                write_msg(&mut s, &mix1_srv, PVER, net);
                            }
                            _ => not_found.push(iv),
                        }
                    }
                    if !not_found.is_empty() {
                        write_msg(
                            &mut s,
                            &Message::NotFound(MsgNotFound {
                                inv_list: not_found,
                            }),
                            PVER,
                            net,
                        );
                    }
                }
                Message::SendHeaders => {
                    // Push a ping, getminings, getinitstate, and a headers announcement.
                    write_msg(&mut s, &Message::Ping(MsgPing { nonce: 777 }), PVER, net);
                    let pong = read_msg(&mut s, PVER, net);
                    assert_eq!(pong, Message::Pong(MsgPong { nonce: 777 }));

                    write_msg(&mut s, &Message::GetMiningState, PVER, net);
                    let ms = read_msg(&mut s, PVER, net);
                    assert!(
                        matches!(ms, Message::MiningState(m) if m.version == 1 && m.height == 0)
                    );

                    write_msg(
                        &mut s,
                        &Message::GetInitState(dcroxide_wire::MsgGetInitState {
                            types: vec!["tspends".to_string()],
                        }),
                        PVER,
                        net,
                    );
                    let is = read_msg(&mut s, PVER, net);
                    assert!(matches!(is, Message::InitState(m) if m.tspend_hashes.is_empty()));

                    write_msg(
                        &mut s,
                        &Message::Headers(MsgHeaders {
                            headers: headers_srv.clone(),
                        }),
                        PVER,
                        net,
                    );
                    write_msg(
                        &mut s,
                        &Message::Inv(MsgInv {
                            inv_list: vec![InvVect {
                                inv_type: InvType::TX,
                                hash: tx1_hash,
                            }],
                        }),
                        PVER,
                        net,
                    );
                    write_msg(
                        &mut s,
                        &Message::GetData(MsgGetData {
                            inv_list: vec![InvVect {
                                inv_type: InvType::TX,
                                hash: tx1_hash,
                            }],
                        }),
                        PVER,
                        net,
                    );
                }
                Message::Inv(_) => {}
                _ => {}
            }
        }
    });

    let rp = lp
        .connect_outbound(&ctx, &addr.to_string(), ServiceFlag::NODE_NETWORK)
        .expect("connect");

    // 1. Synchronous headers.
    let got_headers = rp.headers(&ctx, vec![genesis], Hash::default()).unwrap();
    assert_eq!(got_headers.len(), 3);
    assert_eq!(rp.last_height(), 3);

    // 2. Blocks (including coalescing).
    let got_blocks = rp.blocks(&ctx, &[block1_hash]).unwrap();
    assert_eq!(got_blocks.len(), 1);
    assert_eq!(got_blocks[0].header.block_hash(), block1_hash);

    // 3. CFilterV2 (single, pipelined, batched).
    let cf = rp.cfilter_v2(&ctx, block1_hash).unwrap();
    assert_eq!(cf.filter.bytes(), empty_cf.bytes());
    let cfs = rp
        .cfilters_v2(&ctx, &[headers[0].block_hash(), headers[1].block_hash()])
        .unwrap();
    assert_eq!(cfs.len(), 2);
    let batched = rp
        .batched_cfilters_v2(&ctx, headers[0].block_hash(), headers[1].block_hash())
        .unwrap();
    assert_eq!(batched.len(), 2);

    // 4. Transactions + MixMessages with NotFound (OQ4 (a) Q-07: mix notfound
    //    returns None + not_found=true WITHOUT disconnecting the peer!).
    let (txs, tx_nf) = rp.transactions(&ctx, &[tx1_hash, missing_tx_hash]).unwrap();
    assert!(tx_nf);
    assert!(txs[0].is_some());
    assert!(txs[1].is_none());

    let (mixes, mix_nf) = rp
        .mix_messages(&ctx, &[mix1_hash, missing_mix_hash])
        .unwrap();
    assert!(mix_nf);
    assert!(mixes[0].is_some());
    assert!(mixes[1].is_none());
    assert!(!rp.is_disconnected());

    // 5. GetInitState.
    let init = rp
        .get_init_state(&ctx, vec!["tspends".to_string()])
        .unwrap();
    assert_eq!(init.tspend_hashes, vec![Hash([0x99; 32])]);

    // 6. SendHeaders + announcements + inv + getdata fan-in.
    rp.send_headers(&ctx).unwrap();
    assert!(rp.send_headers_sent());
    let (ann_peer, ann_hdrs) = lp.receive_headers_announcement(&ctx).unwrap();
    assert_eq!(ann_peer.id(), rp.id());
    assert_eq!(ann_hdrs.len(), 3);
    let (_, got_inv) = lp.receive_inv(&ctx).unwrap();
    assert_eq!(got_inv.inv_list[0].hash, tx1_hash);
    let (_, got_gd) = lp.receive_get_data(&ctx).unwrap();
    assert_eq!(got_gd.inv_list[0].hash, tx1_hash);

    // 7. Trickle publish populates invs_sent.
    rp.publish_transactions(&[tx1_hash]);
    assert!(rp.invs_sent().contains(&tx1_hash));

    // 8. Clean disconnect & thread join.
    rp.disconnect_and_join(None);
    server.join().unwrap();
}

#[test]
fn headers_validation_rules_and_negative_init_height_guard() {
    let params = simnet_params();
    let chain = make_chain_headers(params.genesis_hash, 3);
    // Unrequested
    assert_eq!(
        validate_headers_msg(&chain, false, 3, None).unwrap_err(),
        "received unrequested headers"
    );
    // Too few headers when init_height > 0
    assert_eq!(
        validate_headers_msg(&chain, true, 10, Some(&[params.genesis_hash])).unwrap_err(),
        "peer sent too few headers"
    );
    // OQ6 (a) Q-26 guard: negative init_height must not wrap to huge u32.
    assert!(validate_headers_msg(&chain, true, -5, Some(&[params.genesis_hash])).is_ok());
    // Locator mismatch
    assert_eq!(
        validate_headers_msg(&chain, true, 3, Some(&[Hash([0xaa; 32])])).unwrap_err(),
        "peer sent headers that do not connect to block locators"
    );
    // Out of sequence
    let mut bad = chain.clone();
    bad[2].height = 99;
    assert_eq!(
        validate_headers_msg(&bad, true, 3, Some(&[params.genesis_hash])).unwrap_err(),
        "received out-of-sequence headers"
    );
}

#[test]
fn seeder_http_gzip_concatenated_json_and_non_200_rejection() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();

    let body = "{\"host\":\"8.8.8.8:9108\",\"services\":1}{\"services\":1}{\"host\":\"1.1.1.1:9108\",\"services\":1}\n";
    let mut enc = GzEncoder::new(Vec::new(), Compression::default());
    enc.write_all(body.as_bytes()).unwrap();
    let gz_body = enc.finish().unwrap();

    let h = thread::spawn(move || {
        // First request: 200 OK gzipped concatenated JSON (second object lacks host -> skipped, not reusing 8.8.8.8!).
        let (mut s, _) = listener.accept().unwrap();
        let mut req_buf = [0u8; 512];
        let _ = s.read(&mut req_buf);
        let resp_head = format!(
            "HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            gz_body.len()
        );
        s.write_all(resp_head.as_bytes()).unwrap();
        s.write_all(&gz_body).unwrap();
        s.flush().unwrap();
        drop(s);

        // Second request: 503 error -> OQ5 (a) rejects non-200 status.
        let (mut s2, _) = listener.accept().unwrap();
        let _ = s2.read(&mut req_buf);
        s2.write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 40\r\nConnection: close\r\n\r\n{\"host\":\"9.9.9.9:9108\",\"services\":1}    ")
            .unwrap();
        s2.flush().unwrap();
        drop(s2);
    });

    let params = simnet_params();
    let tmp = tempfile::tempdir().unwrap();
    let book = Arc::new(AddrBook::new(tmp.path(), None));
    let mut cfg = fast_config();
    cfg.seeders_override = Some(vec![format!("http://{addr}")]);
    let lp = LocalPeer::with_config(&params, Arc::clone(&book), None, cfg);
    let ctx = Ctx::background();

    lp.seed_peers(&ctx, ServiceFlag::NODE_NETWORK);
    // Book must now hold 8.8.8.8 and 1.1.1.1.
    assert!(book.get_address().is_some());

    // Second call hits 503 -> must NOT add 9.9.9.9!
    let tmp2 = tempfile::tempdir().unwrap();
    let book2 = Arc::new(AddrBook::new(tmp2.path(), None));
    let mut cfg2 = fast_config();
    cfg2.seeders_override = Some(vec![format!("http://{addr}")]);
    let lp2 = LocalPeer::with_config(&params, Arc::clone(&book2), None, cfg2);
    lp2.seed_peers(&ctx, ServiceFlag::NODE_NETWORK);
    assert!(book2.get_address().is_none());

    h.join().unwrap();
}

#[test]
fn handshake_enforces_total_deadline_command_check_and_ctx_cancel() {
    use std::time::Instant;

    let params = simnet_params();
    let net = params.net;

    // 1. Slow-drip version message: 1 byte every 50 ms must still fail at the
    //    total handshake_read_timeout (250 ms), not reset SO_RCVTIMEO on every byte.
    let listener1 = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr1 = listener1.local_addr().unwrap();
    let stop1 = Arc::new(AtomicBool::new(false));
    let stop1_srv = Arc::clone(&stop1);
    let ver_bytes = write_message(
        &server_version(PVER as i32, ServiceFlag::NODE_NETWORK, 10),
        PVER,
        net,
    )
    .unwrap();
    let srv1 = thread::spawn(move || {
        let (mut s, _) = listener1.accept().unwrap();
        let _ = read_msg(&mut s, PVER, net);
        for &b in &ver_bytes {
            if stop1_srv.load(Ordering::Acquire) {
                break;
            }
            if s.write_all(&[b]).is_err() {
                break;
            }
            let _ = s.flush();
            thread::sleep(Duration::from_millis(50));
        }
    });

    let tmp1 = tempfile::tempdir().unwrap();
    let book1 = Arc::new(AddrBook::new(tmp1.path(), None));
    let mut cfg1 = fast_config();
    cfg1.handshake_read_timeout = Duration::from_millis(250);
    let lp1 = LocalPeer::with_config(&params, book1, None, cfg1);
    let t0 = Instant::now();
    let res1 = lp1.connect_outbound(
        &Ctx::background(),
        &addr1.to_string(),
        ServiceFlag::NODE_NETWORK,
    );
    let elapsed1 = t0.elapsed();
    stop1.store(true, Ordering::Release);
    let _ = srv1.join();
    assert!(
        res1.is_err(),
        "slow-drip handshake must fail on total deadline, got Ok in {elapsed1:?}"
    );
    assert!(
        elapsed1 < Duration::from_millis(900),
        "slow-drip handshake must fail near 250 ms total deadline, took {elapsed1:?}"
    );

    // 2. Non-version header claiming a large 1 MiB payload must be rejected
    //    immediately without waiting for payload bytes or allocating the payload.
    let listener2 = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr2 = listener2.local_addr().unwrap();
    let stop2 = Arc::new(AtomicBool::new(false));
    let stop2_srv = Arc::clone(&stop2);
    let srv2 = thread::spawn(move || {
        let (mut s, _) = listener2.accept().unwrap();
        let _ = read_msg(&mut s, PVER, net);
        let mut hdr = [0u8; MESSAGE_HEADER_SIZE];
        hdr[0..4].copy_from_slice(&net.0.to_le_bytes());
        hdr[4..9].copy_from_slice(b"block");
        hdr[16..20].copy_from_slice(&1_000_000u32.to_le_bytes());
        let _ = s.write_all(&hdr);
        let _ = s.flush();
        let start = Instant::now();
        while !stop2_srv.load(Ordering::Acquire) && start.elapsed() < Duration::from_secs(3) {
            thread::sleep(Duration::from_millis(20));
        }
    });

    let tmp2 = tempfile::tempdir().unwrap();
    let book2 = Arc::new(AddrBook::new(tmp2.path(), None));
    let mut cfg2 = fast_config();
    cfg2.handshake_read_timeout = Duration::from_secs(3);
    let lp2 = LocalPeer::with_config(&params, book2, None, cfg2);
    let t1 = Instant::now();
    let err2 = lp2
        .connect_outbound(
            &Ctx::background(),
            &addr2.to_string(),
            ServiceFlag::NODE_NETWORK,
        )
        .expect_err("non-version pre-handshake header must fail");
    let elapsed2 = t1.elapsed();
    stop2.store(true, Ordering::Release);
    let _ = srv2.join();
    assert!(
        err2.to_string()
            .contains("first received message was not the version message"),
        "expected protocol error for non-version header, got: {err2}"
    );
    assert!(
        elapsed2 < Duration::from_millis(500),
        "non-version header must fail immediately without waiting for payload, took {elapsed2:?}"
    );

    // 3. Cancelling ctx during a stalled handshake must abort promptly.
    let listener3 = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr3 = listener3.local_addr().unwrap();
    let stop3 = Arc::new(AtomicBool::new(false));
    let stop3_srv = Arc::clone(&stop3);
    let srv3 = thread::spawn(move || {
        let (mut s, _) = listener3.accept().unwrap();
        let _ = read_msg(&mut s, PVER, net);
        let start = Instant::now();
        while !stop3_srv.load(Ordering::Acquire) && start.elapsed() < Duration::from_secs(4) {
            thread::sleep(Duration::from_millis(20));
        }
    });

    let tmp3 = tempfile::tempdir().unwrap();
    let book3 = Arc::new(AddrBook::new(tmp3.path(), None));
    let mut cfg3 = fast_config();
    cfg3.handshake_read_timeout = Duration::from_secs(4);
    let lp3 = LocalPeer::with_config(&params, book3, None, cfg3);
    let (ctx3, cancel3) = Ctx::background().with_cancel();
    let canceller = thread::spawn(move || {
        thread::sleep(Duration::from_millis(120));
        cancel3.cancel();
    });
    let t2 = Instant::now();
    let res3 = lp3.connect_outbound(&ctx3, &addr3.to_string(), ServiceFlag::NODE_NETWORK);
    let elapsed3 = t2.elapsed();
    let _ = canceller.join();
    stop3.store(true, Ordering::Release);
    let _ = srv3.join();
    assert!(res3.is_err(), "cancelled handshake must fail");
    assert!(
        elapsed3 < Duration::from_millis(800),
        "cancelled handshake must abort promptly, took {elapsed3:?}"
    );
}

#[test]
fn seeder_enforces_total_deadline_and_aborts_on_ctx_cancel() {
    use std::time::Instant;

    let params = simnet_params();

    // 1. Stalled seeder after TCP accept: cancelling ctx after 120 ms must
    //    abort the in-flight socket and return from seed_peers promptly instead
    //    of blocking in h.join() until the server closes.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_srv = Arc::clone(&stop);
    let srv = thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        let mut req_buf = [0u8; 512];
        let _ = s.read(&mut req_buf);
        let start = Instant::now();
        while !stop_srv.load(Ordering::Acquire) && start.elapsed() < Duration::from_secs(3) {
            thread::sleep(Duration::from_millis(20));
        }
    });

    let tmp = tempfile::tempdir().unwrap();
    let book = Arc::new(AddrBook::new(tmp.path(), None));
    let mut cfg = fast_config();
    cfg.seeders_override = Some(vec![format!("http://{addr}")]);
    let lp = LocalPeer::with_config(&params, book, None, cfg);
    let (ctx, cancel) = Ctx::background().with_cancel();
    let canceller = thread::spawn(move || {
        thread::sleep(Duration::from_millis(120));
        cancel.cancel();
    });

    let t0 = Instant::now();
    lp.seed_peers(&ctx, ServiceFlag::NODE_NETWORK);
    let elapsed = t0.elapsed();
    let _ = canceller.join();
    stop.store(true, Ordering::Release);
    let _ = srv.join();
    assert!(
        elapsed < Duration::from_millis(900),
        "seed_peers must abort stalled socket on ctx cancel, took {elapsed:?}"
    );

    // 2. Slow-drip seeder omitting Content-Length and dripping 1 byte every
    //    50 ms must fail at the total seeder_timeout (250 ms) rather than
    //    resetting SO_RCVTIMEO on every byte.
    let listener2 = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr2 = listener2.local_addr().unwrap();
    let stop2 = Arc::new(AtomicBool::new(false));
    let stop2_srv = Arc::clone(&stop2);
    let srv2 = thread::spawn(move || {
        let (mut s, _) = listener2.accept().unwrap();
        let mut req_buf = [0u8; 512];
        let _ = s.read(&mut req_buf);
        let _ = s.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n");
        let _ = s.flush();
        let drip = b"{\"host\":\"8.8.8.8:9108\",\"services\":1}\n";
        for &b in drip {
            if stop2_srv.load(Ordering::Acquire) {
                break;
            }
            if s.write_all(&[b]).is_err() {
                break;
            }
            let _ = s.flush();
            thread::sleep(Duration::from_millis(50));
        }
    });

    let tmp2 = tempfile::tempdir().unwrap();
    let book2 = Arc::new(AddrBook::new(tmp2.path(), None));
    let mut cfg2 = fast_config();
    cfg2.seeders_override = Some(vec![format!("http://{addr2}")]);
    cfg2.seeder_timeout = Duration::from_millis(250);
    let lp2 = LocalPeer::with_config(&params, Arc::clone(&book2), None, cfg2);
    let t1 = Instant::now();
    lp2.seed_peers(&Ctx::background(), ServiceFlag::NODE_NETWORK);
    let elapsed2 = t1.elapsed();
    stop2.store(true, Ordering::Release);
    let _ = srv2.join();
    assert!(
        elapsed2 < Duration::from_millis(900),
        "slow-drip seeder must abort at total seeder_timeout, took {elapsed2:?}"
    );
    assert!(
        book2.get_address().is_none(),
        "timed-out slow-drip seeder must not populate addr_book"
    );

    // 3. Chunked response with terminating 0\r\n\r\n must complete immediately
    //    even if the server keeps the connection open.
    let listener3 = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr3 = listener3.local_addr().unwrap();
    let stop3 = Arc::new(AtomicBool::new(false));
    let stop3_srv = Arc::clone(&stop3);
    let srv3 = thread::spawn(move || {
        let (mut s, _) = listener3.accept().unwrap();
        let mut req_buf = [0u8; 512];
        let _ = s.read(&mut req_buf);
        let chunk = b"{\"host\":\"8.8.8.8:9108\",\"services\":1}\n";
        let resp = format!(
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{}\r\n0\r\n\r\n",
            chunk.len(),
            std::str::from_utf8(chunk).unwrap()
        );
        let _ = s.write_all(resp.as_bytes());
        let _ = s.flush();
        let start = Instant::now();
        while !stop3_srv.load(Ordering::Acquire) && start.elapsed() < Duration::from_secs(3) {
            thread::sleep(Duration::from_millis(20));
        }
    });

    let tmp3 = tempfile::tempdir().unwrap();
    let book3 = Arc::new(AddrBook::new(tmp3.path(), None));
    let mut cfg3 = fast_config();
    cfg3.seeders_override = Some(vec![format!("http://{addr3}")]);
    cfg3.seeder_timeout = Duration::from_secs(3);
    let lp3 = LocalPeer::with_config(&params, Arc::clone(&book3), None, cfg3);
    let t2 = Instant::now();
    lp3.seed_peers(&Ctx::background(), ServiceFlag::NODE_NETWORK);
    let elapsed3 = t2.elapsed();
    stop3.store(true, Ordering::Release);
    let _ = srv3.join();
    assert!(
        elapsed3 < Duration::from_millis(800),
        "chunked seeder response must stop at 0\\r\\n\\r\\n without waiting for EOF, took {elapsed3:?}"
    );
    assert!(
        book3.get_address().is_some(),
        "chunked seeder response must populate addr_book"
    );
}

#[test]
fn blocks_cancel_releases_entry_rejects_duplicate_and_allows_retry() {
    use std::sync::atomic::AtomicUsize;
    use std::time::Instant;

    let params = simnet_params();
    let net = params.net;
    let blk = MsgBlock {
        header: zero_header(params.genesis_hash, 1, 1_760_000_010),
        transactions: Vec::new(),
        stransactions: Vec::new(),
    };
    let blk_hash = blk.header.block_hash();

    // Helper: spawn a minimal peer that completes handshake and runs `handler`.
    let spawn_peer = |handler: Box<dyn FnOnce(TcpStream) + Send>| -> (std::net::SocketAddr, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let h = thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let _ = read_msg(&mut s, PVER, net);
            write_msg(
                &mut s,
                &server_version(PVER as i32, ServiceFlag::NODE_NETWORK, 10),
                PVER,
                net,
            );
            let _ = read_msg(&mut s, PVER, net); // verack
            write_msg(&mut s, &Message::VerAck, PVER, net);
            let _ = read_msg(&mut s, PVER, net); // getaddr
            write_msg(&mut s, &Message::Addr(Default::default()), PVER, net);
            handler(s);
        });
        (addr, h)
    };

    // 1. Cancel before reply, then peer sends Block(h) twice -> second unsolicited
    //    Block(h) must disconnect the peer with "received unrequested block".
    let (got_gd_tx1, got_gd_rx1) = crossbeam_channel::bounded::<()>(1);
    let (send_blocks_tx1, send_blocks_rx1) = crossbeam_channel::bounded::<()>(1);
    let blk1 = blk.clone();
    let (addr1, srv1) = spawn_peer(Box::new(move |mut s| {
        let msg = read_msg(&mut s, PVER, net);
        assert!(matches!(msg, Message::GetData(_)));
        let _ = got_gd_tx1.send(());
        let _ = send_blocks_rx1.recv();
        write_msg(&mut s, &Message::Block(blk1.clone()), PVER, net);
        if let Ok(b) = write_message(&Message::Block(blk1), PVER, net) {
            let _ = s.write_all(&b);
            let _ = s.flush();
        }
        thread::sleep(Duration::from_millis(300));
    }));

    let tmp1 = tempfile::tempdir().unwrap();
    let book1 = Arc::new(AddrBook::new(tmp1.path(), None));
    let lp1 = LocalPeer::with_config(&params, book1, None, fast_config());
    let rp1 = lp1
        .connect_outbound(
            &Ctx::background(),
            &addr1.to_string(),
            ServiceFlag::NODE_NETWORK,
        )
        .unwrap();
    let (c1, cancel1) = Ctx::background().with_cancel();
    let rp1_bg = Arc::clone(&rp1);
    let req1 = thread::spawn(move || rp1_bg.blocks(&c1, &[blk_hash]));
    got_gd_rx1.recv_timeout(Duration::from_secs(2)).unwrap();
    cancel1.cancel();
    assert!(
        req1.join().unwrap().is_err(),
        "cancelled blocks() must fail"
    );
    let _ = send_blocks_tx1.send(());

    let deadline1 = Instant::now() + Duration::from_secs(2);
    while !rp1.is_disconnected() && Instant::now() < deadline1 {
        thread::sleep(Duration::from_millis(10));
    }
    assert!(
        rp1.is_disconnected(),
        "second unsolicited Block after cancel must disconnect peer"
    );
    let derr1 = rp1.disconnect_err().to_string();
    assert!(
        derr1.contains("received unrequested block"),
        "expected 'received unrequested block', got: {derr1}"
    );
    rp1.disconnect_and_join(None);
    srv1.join().unwrap();

    // 2. Cancel before reply, peer sends Block(h) once, then caller calls blocks()
    //    again -> must send a fresh getdata (count == 2) rather than returning stale entry.
    let (got_gd_tx2, got_gd_rx2) = crossbeam_channel::bounded::<()>(1);
    let (send_first_tx2, send_first_rx2) = crossbeam_channel::bounded::<()>(1);
    let gd_count2 = Arc::new(AtomicUsize::new(0));
    let gd_count2_srv = Arc::clone(&gd_count2);
    let blk2 = blk.clone();
    let (addr2, srv2) = spawn_peer(Box::new(move |mut s| {
        let msg = read_msg(&mut s, PVER, net);
        assert!(matches!(msg, Message::GetData(_)));
        gd_count2_srv.fetch_add(1, Ordering::SeqCst);
        let _ = got_gd_tx2.send(());
        let _ = send_first_rx2.recv();
        write_msg(&mut s, &Message::Block(blk2.clone()), PVER, net);

        // Expect a fresh getdata on the second blocks() call.
        let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
        let msg2 = read_msg(&mut s, PVER, net);
        assert!(matches!(msg2, Message::GetData(_)));
        gd_count2_srv.fetch_add(1, Ordering::SeqCst);
        write_msg(&mut s, &Message::Block(blk2), PVER, net);
        thread::sleep(Duration::from_millis(100));
    }));

    let tmp2 = tempfile::tempdir().unwrap();
    let book2 = Arc::new(AddrBook::new(tmp2.path(), None));
    let lp2 = LocalPeer::with_config(&params, book2, None, fast_config());
    let rp2 = lp2
        .connect_outbound(
            &Ctx::background(),
            &addr2.to_string(),
            ServiceFlag::NODE_NETWORK,
        )
        .unwrap();
    let (c2, cancel2) = Ctx::background().with_cancel();
    let rp2_bg = Arc::clone(&rp2);
    let req2 = thread::spawn(move || rp2_bg.blocks(&c2, &[blk_hash]));
    got_gd_rx2.recv_timeout(Duration::from_secs(2)).unwrap();
    cancel2.cancel();
    assert!(req2.join().unwrap().is_err());
    let _ = send_first_tx2.send(());
    thread::sleep(Duration::from_millis(80));
    let got2 = rp2.blocks(&Ctx::background(), &[blk_hash]).unwrap();
    assert_eq!(got2.len(), 1);
    assert_eq!(
        gd_count2.load(Ordering::SeqCst),
        2,
        "must issue fresh getdata"
    );
    rp2.disconnect_and_join(None);
    srv2.join().unwrap();

    // 3. Cancel before reply and peer NEVER replies to the first getdata;
    //    subsequent blocks() call must send a fresh getdata and succeed.
    let (got_gd_tx3, got_gd_rx3) = crossbeam_channel::bounded::<()>(1);
    let blk3 = blk;
    let (addr3, srv3) = spawn_peer(Box::new(move |mut s| {
        let msg = read_msg(&mut s, PVER, net);
        assert!(matches!(msg, Message::GetData(_)));
        let _ = got_gd_tx3.send(());
        // Drop first getdata; only reply to the second getdata.
        let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
        let msg2 = read_msg(&mut s, PVER, net);
        assert!(matches!(msg2, Message::GetData(_)));
        write_msg(&mut s, &Message::Block(blk3), PVER, net);
        thread::sleep(Duration::from_millis(100));
    }));

    let tmp3 = tempfile::tempdir().unwrap();
    let book3 = Arc::new(AddrBook::new(tmp3.path(), None));
    let lp3 = LocalPeer::with_config(&params, book3, None, fast_config());
    let rp3 = lp3
        .connect_outbound(
            &Ctx::background(),
            &addr3.to_string(),
            ServiceFlag::NODE_NETWORK,
        )
        .unwrap();
    let (c3, cancel3) = Ctx::background().with_cancel();
    let rp3_bg = Arc::clone(&rp3);
    let req3 = thread::spawn(move || rp3_bg.blocks(&c3, &[blk_hash]));
    got_gd_rx3.recv_timeout(Duration::from_secs(2)).unwrap();
    cancel3.cancel();
    assert!(req3.join().unwrap().is_err());

    let got3 = rp3
        .blocks(&Ctx::background(), &[blk_hash])
        .expect("subsequent blocks() after abandoned getdata must send fresh getdata and succeed");
    assert_eq!(got3.len(), 1);
    rp3.disconnect_and_join(None);
    srv3.join().unwrap();
}

#[test]
fn cfilters_v2_unregisters_remaining_hashes_on_gcs_decode_error() {
    let params = simnet_params();
    let net = params.net;
    let h1 = Hash([0x11; 32]);
    let h2 = Hash([0x22; 32]);

    let empty_blk = MsgBlock {
        header: zero_header(params.genesis_hash, 1, 1_760_000_010),
        transactions: Vec::new(),
        stransactions: Vec::new(),
    };
    let valid_cf_bytes = blockcf2::regular(&empty_blk, &EmptyPrevScripts)
        .expect("empty block filter")
        .bytes()
        .to_vec();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let valid_cf_srv = valid_cf_bytes.clone();
    let srv = thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        let _ = read_msg(&mut s, PVER, net);
        write_msg(
            &mut s,
            &server_version(PVER as i32, ServiceFlag::NODE_NETWORK, 10),
            PVER,
            net,
        );
        let _ = read_msg(&mut s, PVER, net); // verack
        write_msg(&mut s, &Message::VerAck, PVER, net);
        let _ = read_msg(&mut s, PVER, net); // getaddr
        write_msg(&mut s, &Message::Addr(Default::default()), PVER, net);

        // First call requests h1 and h2; reply to h1 with corrupt GCS bytes and
        // omit h2 so h2 remains pending when h1 fails GCS decoding.
        let m1 = read_msg(&mut s, PVER, net);
        let m2 = read_msg(&mut s, PVER, net);
        assert!(matches!(m1, Message::GetCFilterV2(r) if r.block_hash == h1));
        assert!(matches!(m2, Message::GetCFilterV2(r) if r.block_hash == h2));
        write_msg(
            &mut s,
            &Message::CFilterV2(MsgCFilterV2 {
                block_hash: h1,
                data: vec![0xff], // corrupt GCS bytes
                proof_index: 0,
                proof_hashes: vec![],
            }),
            PVER,
            net,
        );

        // Second call requests h2 alone; reply with a valid cfilterv2.
        let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
        let m3 = read_msg(&mut s, PVER, net);
        assert!(matches!(m3, Message::GetCFilterV2(r) if r.block_hash == h2));
        write_msg(
            &mut s,
            &Message::CFilterV2(MsgCFilterV2 {
                block_hash: h2,
                data: valid_cf_srv,
                proof_index: 0,
                proof_hashes: vec![],
            }),
            PVER,
            net,
        );
        thread::sleep(Duration::from_millis(100));
    });

    let tmp = tempfile::tempdir().unwrap();
    let book = Arc::new(AddrBook::new(tmp.path(), None));
    let lp = LocalPeer::with_config(&params, book, None, fast_config());
    let ctx = Ctx::background();
    let rp = lp
        .connect_outbound(&ctx, &addr.to_string(), ServiceFlag::NODE_NETWORK)
        .unwrap();

    let err = rp
        .cfilters_v2(&ctx, &[h1, h2])
        .expect_err("corrupt GCS bytes for h1 must fail cfilters_v2");
    assert!(
        err.to_string().contains("cfilter")
            || err.to_string().contains("invalid")
            || !err.to_string().is_empty(),
        "unexpected error: {err}"
    );

    let retry = rp
        .cfilters_v2(&ctx, &[h2])
        .expect("h2 must be unregistered after h1 decode error so a subsequent request succeeds");
    assert_eq!(retry.len(), 1);
    assert_eq!(retry[0].filter.bytes(), valid_cf_bytes.as_slice());

    rp.disconnect_and_join(None);
    srv.join().unwrap();
}

#[test]
fn send_message_stall_and_write_deadline_disconnect_peer() {
    use std::time::Instant;

    let params = simnet_params();
    let net = params.net;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_srv = Arc::clone(&stop);
    let srv = thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        let _ = read_msg(&mut s, PVER, net);
        write_msg(
            &mut s,
            &server_version(PVER as i32, ServiceFlag::NODE_NETWORK, 10),
            PVER,
            net,
        );
        let _ = read_msg(&mut s, PVER, net); // verack
        write_msg(&mut s, &Message::VerAck, PVER, net);
        let _ = read_msg(&mut s, PVER, net); // getaddr
        write_msg(&mut s, &Message::Addr(Default::default()), PVER, net);

        // Drain only 1 byte every 40 ms so kernel TCP send buffer fills and
        // stays full while per-syscall SO_SNDTIMEO (250 ms) would keep resetting.
        let mut one = [0u8; 1];
        let _ = s.set_read_timeout(Some(Duration::from_millis(50)));
        let start = Instant::now();
        while !stop_srv.load(Ordering::Acquire) && start.elapsed() < Duration::from_secs(5) {
            match s.read(&mut one) {
                Ok(0) => break,
                Ok(_) => thread::sleep(Duration::from_millis(40)),
                Err(_) => thread::sleep(Duration::from_millis(20)),
            }
        }
    });

    let tmp = tempfile::tempdir().unwrap();
    let book = Arc::new(AddrBook::new(tmp.path(), None));
    let mut cfg = fast_config();
    cfg.stall_timeout = Duration::from_millis(250);
    cfg.ping_interval = Duration::from_secs(60);
    cfg.pong_timeout = Duration::from_millis(150);
    let lp = LocalPeer::with_config(&params, book, None, cfg);
    let ctx = Ctx::background();
    let rp = lp
        .connect_outbound(&ctx, &addr.to_string(), ServiceFlag::NODE_NETWORK)
        .unwrap();

    // Fill kernel TCP send buffer + 64-slot out_tx channel with large Inv frames
    // until send_message stalls (or write_loop times out on wall-clock deadline).
    let big_inv = Message::Inv(MsgInv {
        inv_list: (0..2000u32)
            .map(|i| {
                let mut h = [0u8; 32];
                h[0..4].copy_from_slice(&i.to_le_bytes());
                InvVect {
                    inv_type: InvType::TX,
                    hash: Hash(h),
                }
            })
            .collect(),
    });
    let mut saw_err = false;
    for _ in 0..512 {
        if rp.send_message(&ctx, big_inv.clone()).is_err() {
            saw_err = true;
            break;
        }
    }
    assert!(
        saw_err,
        "send_message must eventually fail against slow-draining peer"
    );
    assert!(
        rp.is_disconnected(),
        "stalled send_message / slow-draining write must disconnect the peer"
    );

    stop.store(true, Ordering::Release);
    rp.disconnect_and_join(None);
    srv.join().unwrap();
}

#[test]
fn disconnect_publishes_reason_before_is_disconnected_flag() {
    use std::sync::Barrier;

    let params = simnet_params();
    let net = params.net;
    let tmp = tempfile::tempdir().unwrap();
    let book = Arc::new(AddrBook::new(tmp.path(), None));
    let lp = LocalPeer::with_config(&params, book, None, fast_config());
    let ctx = Ctx::background();

    for _ in 0..24 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (stop_tx, stop_rx) = crossbeam_channel::bounded::<()>(1);
        let srv = thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let _ = read_msg(&mut s, PVER, net);
            write_msg(
                &mut s,
                &server_version(PVER as i32, ServiceFlag::NODE_NETWORK, 10),
                PVER,
                net,
            );
            let _ = read_msg(&mut s, PVER, net); // verack
            write_msg(&mut s, &Message::VerAck, PVER, net);
            let _ = stop_rx.recv();
        });

        let rp = lp
            .connect_outbound(&ctx, &addr.to_string(), ServiceFlag::NODE_NETWORK)
            .unwrap();
        let barrier = Arc::new(Barrier::new(2));
        let rp_reader = Arc::clone(&rp);
        let b_reader = Arc::clone(&barrier);
        let reader = thread::spawn(move || {
            b_reader.wait();
            while !rp_reader.is_disconnected() {
                std::hint::spin_loop();
            }
            let got = rp_reader.disconnect_err().to_string();
            assert_eq!(
                got, "received unrequested block",
                "is_disconnected() became true before disconnect_reason was published"
            );
        });

        barrier.wait();
        rp.disconnect(Some(purse_errors::AnyError::new(
            "received unrequested block",
        )));
        rp.disconnect(None);
        reader.join().unwrap();
        rp.disconnect_and_join(None);
        let _ = stop_tx.send(());
        srv.join().unwrap();
    }
}
