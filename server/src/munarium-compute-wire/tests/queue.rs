// SPDX-License-Identifier: Apache-2.0
use munarium_compute_wire::{
    queue::{self, Admission, Upload},
    v1::{self, FailureKind, Open},
    v2::{transfer_reply::Frame as Reply, transfer_request::Frame as Request, *},
    LARGE, STANDARD,
};
use prost::Message;
use sha2::{Digest, Sha256};

#[test]
fn backlog_is_based_on_both_total_budgets_and_never_authorizes_a_run() {
    let mut c = Capacity {
        usable_bytes: 3 * queue::STANDARD_RESERVATION_BYTES,
        reserved_bytes: queue::STANDARD_RESERVATION_BYTES,
        usable_millicores: 2 * queue::STANDARD_MIN_MILLICORES,
        reserved_millicores: queue::STANDARD_MIN_MILLICORES,
        ..Capacity::default()
    };
    assert_eq!(c.unsealed_limit(), Ok(4));
    c.usable_bytes = queue::STANDARD_RESERVATION_BYTES;
    assert_eq!(c.unsealed_limit(), Ok(2));
    c.reserved_bytes = 0;
    c.reserved_millicores = 0;
    let mut bad = c;
    bad.quarantined = true;
    assert!(bad.unsealed_limit().is_err());
    bad = c;
    bad.draining = true;
    assert!(bad.unsealed_limit().is_err());
    for value in [c.usable_bytes - 1, u64::MAX] {
        bad = c;
        bad.usable_bytes = value;
        assert!(bad.unsealed_limit().is_err());
    }
    for value in [queue::STANDARD_MIN_MILLICORES - 1, u64::MAX] {
        bad = c;
        bad.usable_millicores = value;
        assert!(bad.unsealed_limit().is_err());
    }
    bad = c;
    bad.reserved_bytes = c.usable_bytes + 1;
    assert!(bad.unsealed_limit().is_err());
    bad = c;
    bad.reserved_millicores = c.usable_millicores + 1;
    assert!(bad.unsealed_limit().is_err());
}

fn hello() -> Hello {
    Hello {
        protocol_version: 2,
        environment: "env".into(),
        queue: "default".into(),
        owner: vec![1; 16],
        nonce: vec![2; 16],
    }
}

fn welcome() -> Welcome {
    Welcome {
        protocol_version: 2,
        worker: vec![3; 16],
        worker_sha256: vec![4; 32],
        profiles: vec![
            queue::profile(STANDARD, 1_000_000_000, 256).unwrap(),
            queue::profile(LARGE, 1_000_000_000, 256).unwrap(),
        ],
        nonce: hello().nonce,
        connection_age_seconds: 0,
    }
}

fn ticket() -> (Membership, Pull, Bind) {
    let members = Membership {
        revision: 5,
        owners: vec![hello().owner, vec![6; 16]],
    };
    let pull = Pull {
        worker: welcome().worker,
        ticket: 7,
        revision: 5,
        fits: vec![STANDARD.into()],
        lifetime_ms: 750,
        lookup_owner: vec![6; 16],
    };
    let bind = Bind {
        worker: pull.worker.clone(),
        ticket: 7,
        owner: hello().owner,
        nonce: hello().nonce,
        generation: 9,
        profile: STANDARD.into(),
        program_bytes: 1,
        table_bytes: 2,
    };
    (members, pull, bind)
}

fn open() -> Open {
    Open {
        date_columns: Vec::new(),
        protocol_version: 2,
        run_id: "r".into(),
        profile: STANDARD.into(),
        artifact_sha256: Sha256::digest(b"x\n").to_vec(),
        program_sha256: Sha256::digest(b"f").to_vec(),
        table_bytes: 2,
        program_bytes: 1,
        expected_rows: Some(0),
        columns: vec![v1::Column {
            name: "x".into(),
            nullable: false,
        }],
        output_bytes: 32768,
        deadline_ms: 15000,
    }
}

#[test]
fn greeting_binds_version_queue_profile_and_connection() {
    let mut h = hello();
    h.validate("env", "default").unwrap();
    assert!(h.validate("env", "different").is_err());
    assert!(h.validate("other", "default").is_err());
    h.protocol_version = 1;
    assert!(h.validate("env", "default").is_err());
    let mut w = welcome();
    let check = |v: &Welcome| v.validate(&h.nonce, 1_000_000_000, 256);
    check(&w).unwrap();
    assert_eq!(w.profiles[0].rows, 100_000);
    assert_eq!(w.profiles[1].rows, 1_000_000);
    assert_eq!(w.profiles[1].process_bytes, 1 << 30);
    w.profiles[1].sandbox_bytes += 1;
    assert!(check(&w).is_err());
    w.profiles.pop();
    check(&w).unwrap();
    w.profiles[0].fuel_base += 1;
    assert!(check(&w).is_err());
    assert!(welcome().validate(&[8; 16], 1_000_000_000, 256).is_err());
    assert!(queue::profile("other", 1, 2).is_err());
}

#[test]
fn stale_membership_wrong_worker_or_wrong_owner_cannot_bind() {
    let (mut m, mut p, b) = ticket();
    m.validate(4).unwrap();
    p.validate(&welcome(), &m, 6).unwrap();
    b.validate(&hello(), &m, &p).unwrap();
    assert!(p.validate(&welcome(), &m, 7).is_err());
    let mut other = b.clone();
    other.worker[1] += 1;
    assert!(other.validate(&hello(), &m, &p).is_err());
    other = b.clone();
    other.nonce[0] += 1;
    assert!(other.validate(&hello(), &m, &p).is_err());
    let mut hint = Head {
        ticket: p.ticket,
        revision: m.revision,
        owner: b.owner.clone(),
    };
    assert_eq!(hint.validate(&m, &p), Ok(queue::HeadStatus::Current));
    hint.owner.clear();
    assert_eq!(hint.validate(&m, &p), Ok(queue::HeadStatus::Current));
    hint.ticket -= 1;
    assert_eq!(hint.validate(&m, &p), Ok(queue::HeadStatus::Late));
    m.revision += 1;
    assert!(b.validate(&hello(), &m, &p).is_err());
    assert!(p.validate(&welcome(), &m, 6).is_err());
    p.revision = m.revision;
    m.owners.remove(0);
    assert!(b.validate(&hello(), &m, &p).is_err());
    m.owners.push(vec![6; 16]);
    assert!(m.validate(5).is_err());
}

#[test]
fn bind_and_open_must_match_the_live_offer_and_each_other() {
    let (m, p, b) = ticket();
    for bad in [
        Bind {
            program_bytes: 0,
            ..b.clone()
        },
        Bind {
            program_bytes: 8193,
            ..b.clone()
        },
        Bind {
            table_bytes: (32 << 20) + 1,
            ..b.clone()
        },
        Bind {
            profile: LARGE.into(),
            ..b.clone()
        },
        Bind {
            generation: 0,
            ..b.clone()
        },
    ] {
        assert!(bad.validate(&hello(), &m, &p).is_err());
    }
    let mut o = open();
    assert_eq!(queue::validate_open(&b, &o).unwrap().as_millis(), 15000);
    assert!(munarium_compute_wire::validate_open(&o).is_err());
    o.protocol_version = 1;
    munarium_compute_wire::validate_open(&o).unwrap();
    assert!(Upload::new(&b, o).is_err());
    for bad in [
        Open {
            profile: LARGE.into(),
            ..open()
        },
        Open {
            table_bytes: 3,
            ..open()
        },
        Open {
            program_bytes: 2,
            ..open()
        },
        Open {
            expected_rows: Some(100001),
            ..open()
        },
        Open {
            deadline_ms: 0,
            ..open()
        },
    ] {
        assert!(Upload::new(&b, bad).is_err());
    }
}

fn reply(frame: Reply) -> TransferReply {
    TransferReply { frame: Some(frame) }
}

#[test]
fn refusal_stops_being_requeueable_after_the_fence() {
    let (_, _, b) = ticket();
    let f = v1::Failure::new(FailureKind::Overloaded, "busy", "Busy");
    let refusal = reply(Reply::Refused(v1::Refused {
        failure: Some(f.clone()),
    }));
    assert_eq!(
        queue::before_ready(&b, refusal.clone()),
        Ok(Admission::Requeue(f.clone()))
    );
    assert_eq!(queue::after_open(&welcome(), refusal), Err(f));
    let ready = Ready {
        ticket: 7,
        generation: 9,
        lifetime_ms: 1000,
    };
    assert!(matches!(
        queue::before_ready(&b, reply(Reply::Ready(ready))),
        Ok(Admission::Ready(_))
    ));
    assert!(queue::after_open(&welcome(), reply(Reply::Ready(ready))).is_err());
    assert!(Ready {
        generation: 8,
        ..ready
    }
    .validate(&b)
    .is_err());
    let admitted = reply(Reply::Admitted(v1::Admitted {
        worker_sha256: welcome().worker_sha256,
    }));
    assert!(queue::before_ready(&b, admitted.clone()).is_err());
    queue::after_open(&welcome(), admitted).unwrap();
    assert!(queue::after_open(
        &welcome(),
        reply(Reply::Admitted(v1::Admitted {
            worker_sha256: vec![5; 32]
        }))
    )
    .is_err());
    let cleanup = Cleanup {
        ticket: 7,
        generation: 9,
    };
    assert!(cleanup.matches(&b));
    assert!(!Cleanup {
        ticket: 6,
        ..cleanup
    }
    .matches(&b));
    assert!(!Cleanup {
        generation: 8,
        ..cleanup
    }
    .matches(&b));
}

fn frame(frame: Request) -> TransferRequest {
    TransferRequest { frame: Some(frame) }
}

#[test]
fn upload_preserves_order_hash_and_first_error() {
    let (_, _, b) = ticket();
    let start = || Upload::new(&b, open()).unwrap();
    let program = || frame(Request::Program(b"f".to_vec()));
    let table = || frame(Request::Table(b"x\n".to_vec()));
    let mut u = start();
    u.push(program()).unwrap();
    u.push(table()).unwrap();
    let input = u.finish().unwrap();
    assert_eq!(input.open, open());
    assert_eq!(input.program, b"f");
    assert_eq!(input.table, b"x\n");
    for wrong in [
        table(),
        frame(Request::Bind(b.clone())),
        frame(Request::Open(open())),
        TransferRequest::default(),
    ] {
        let mut u = start();
        assert!(u.push(wrong).is_err());
        assert!(u.push(program()).is_err());
        assert!(u.finish().is_err());
    }
    let mut u = start();
    u.push(program()).unwrap();
    u.push(frame(Request::Table(b"y\n".to_vec()))).unwrap();
    assert_eq!(
        u.finish().err().unwrap().kind(),
        FailureKind::EvidenceHashMismatch
    );
}

#[test]
fn private_frames_round_trip_without_debug_contents() {
    let r = frame(Request::Program(b"secret".to_vec()));
    let bytes = r.encode_to_vec();
    assert_eq!(bytes, b"\x1a\x06secret");
    assert_eq!(TransferRequest::decode(bytes.as_slice()).unwrap(), r);
    assert_eq!(format!("{r:?}"), "v2::TransferRequest { .. }");
    assert_eq!(
        format!("{:?}", r.frame.unwrap()),
        "v2::transfer_request::Frame { .. }"
    );
    let request = ControlRequest {
        frame: Some(control_request::Frame::Hello(hello())),
    };
    assert_eq!(
        ControlRequest::decode(request.encode_to_vec().as_slice()).unwrap(),
        request
    );
    assert!(!format!("{:?}", request.frame.unwrap()).contains("default"));
}

#[test]
fn malformed_greetings_and_memberships_are_refused() {
    let check = |w: Welcome| w.validate(&hello().nonce, 1_000_000_000, 256);
    for bad in [vec![0; 16], vec![1; 15]] {
        assert!(Hello {
            owner: bad.clone(),
            ..hello()
        }
        .validate("env", "default")
        .is_err());
        assert!(Hello {
            nonce: bad.clone(),
            ..hello()
        }
        .validate("env", "default")
        .is_err());
        assert!(check(Welcome {
            worker: bad.clone(),
            ..welcome()
        })
        .is_err());
        assert!(Welcome {
            nonce: bad.clone(),
            ..welcome()
        }
        .validate(&bad, 1_000_000_000, 256)
        .is_err());
        assert!(Membership {
            revision: 1,
            owners: vec![bad]
        }
        .validate(0)
        .is_err());
    }
    let mut w = welcome();
    w.worker_sha256.pop();
    assert!(check(w).is_err());
    let mut w = welcome();
    w.profiles.reverse();
    assert!(check(w).is_err());
    let mut w = welcome();
    w.profiles[1] = w.profiles[0].clone();
    assert!(check(w).is_err());
    assert!(check(Welcome {
        profiles: vec![],
        ..welcome()
    })
    .is_err());
    assert!(check(Welcome {
        protocol_version: 1,
        ..welcome()
    })
    .is_err());
}

#[test]
fn pull_and_bind_require_the_right_peer_and_lifetime() {
    let (m, p, b) = ticket();
    for bad in [
        Pull {
            lookup_owner: vec![9; 16],
            ..p.clone()
        },
        Pull {
            fits: vec![],
            ..p.clone()
        },
        Pull {
            fits: vec![STANDARD.into(), STANDARD.into()],
            ..p.clone()
        },
        Pull {
            fits: vec!["other".into()],
            ..p.clone()
        },
        Pull {
            lifetime_ms: 0,
            ..p.clone()
        },
        Pull {
            lifetime_ms: 751,
            ..p.clone()
        },
        Pull {
            worker: vec![7; 16],
            ..p.clone()
        },
    ] {
        assert!(bad.validate(&welcome(), &m, 6).is_err());
    }
    let mut only_standard = welcome();
    only_standard.profiles.pop();
    assert!(Pull {
        fits: vec![LARGE.into()],
        ..p.clone()
    }
    .validate(&only_standard, &m, 6)
    .is_err());
    for bad in [
        Bind {
            owner: m.owners[1].clone(),
            ..b.clone()
        },
        Bind {
            ticket: 8,
            ..b.clone()
        },
    ] {
        assert!(bad.validate(&hello(), &m, &p).is_err());
    }
    let r = Ready {
        ticket: 7,
        generation: 9,
        lifetime_ms: 1000,
    };
    for bad in [
        Ready { ticket: 8, ..r },
        Ready {
            lifetime_ms: 0,
            ..r
        },
        Ready {
            lifetime_ms: 1001,
            ..r
        },
    ] {
        assert!(bad.validate(&b).is_err());
    }
}

#[test]
fn obsolete_hints_can_be_ignored_but_future_or_malformed_hints_are_errors() {
    let (m, p, b) = ticket();
    let h = Head {
        ticket: p.ticket,
        revision: m.revision,
        owner: b.owner,
    };
    let late = Head {
        revision: 4,
        ..h.clone()
    };
    assert_eq!(late.validate(&m, &p), Ok(queue::HeadStatus::Late));
    for bad in [
        Head {
            ticket: 8,
            ..h.clone()
        },
        Head {
            revision: 6,
            ..h.clone()
        },
        Head {
            owner: vec![7; 16],
            ..h.clone()
        },
        Head {
            owner: vec![0; 16],
            ..late.clone()
        },
        Head {
            owner: vec![1; 15],
            ..late
        },
    ] {
        assert!(bad.validate(&m, &p).is_err());
    }
}

#[test]
fn membership_can_advance_without_a_replacement_ticket() {
    let (mut m, p, b) = ticket();
    let mut h = Head {
        ticket: p.ticket,
        revision: m.revision,
        owner: b.owner,
    };
    m.revision -= 1;
    assert!(h.validate(&m, &p).is_err());
    m.revision = p.revision + 1;
    m.owners.retain(|owner| *owner != h.owner);
    assert_eq!(h.validate(&m, &p), Ok(queue::HeadStatus::Late));
    h.ticket += 1;
    assert!(h.validate(&m, &p).is_err());
    h.ticket = p.ticket;
    h.owner.pop();
    assert!(h.validate(&m, &p).is_err());
}

#[test]
fn missing_and_invalid_refusals_end_the_stream() {
    let (_, _, b) = ticket();
    for bad in [
        TransferReply::default(),
        reply(Reply::Refused(v1::Refused::default())),
        reply(Reply::Refused(v1::Refused {
            failure: Some(v1::Failure::default()),
        })),
    ] {
        assert!(queue::before_ready(&b, bad.clone()).is_err());
        assert_eq!(
            queue::after_open(&welcome(), bad),
            Err(munarium_compute_wire::incompatible())
        );
    }
}

#[test]
fn short_input_and_a_chunk_after_the_last_byte_fail() {
    let (_, _, b) = ticket();
    let mut u = Upload::new(&b, open()).unwrap();
    u.push(frame(Request::Program(b"f".to_vec()))).unwrap();
    assert!(u.finish().is_err());
    let mut u = Upload::new(&b, open()).unwrap();
    u.push(frame(Request::Program(b"f".to_vec()))).unwrap();
    u.push(frame(Request::Table(b"x\n".to_vec()))).unwrap();
    assert!(u.push(frame(Request::Table(vec![1]))).is_err());
    assert!(u.finish().is_err());
}
