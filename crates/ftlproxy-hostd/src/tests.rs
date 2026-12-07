// SPDX-License-Identifier: GPL-3.0-only

use std::error::Error;
use std::fs;
use std::io::{self, ErrorKind};
use std::net::{Ipv4Addr, SocketAddr, TcpListener};
use std::path::{Path, PathBuf};

use clap::Parser;
use clap::error::ErrorKind as CliErrorKind;
use ftlproxy_exec_local::LocalOpenError;
use ftlproxy_exec_transport::{Address, Listener, TcpAddress};

use crate::endpoint::Endpoint;
use crate::failure::HostdFailed;
use crate::startup::Startup;
use crate::{Cli, Command, Serve, run};

fn serve_tcp(render: PathBuf, log_dir: Option<PathBuf>, addr: SocketAddr) -> Command {
    Command::Serve(Serve {
        render: Some(render),
        log_dir,
        addr: vec![addr],
        unix: Vec::new(),
        vsock: Vec::new(),
        allow_cid: Vec::new(),
    })
}

fn loopback(port: u16) -> SocketAddr {
    (Ipv4Addr::LOCALHOST, port).into()
}

fn parsed(arguments: &[&str]) -> Result<Cli, clap::Error> {
    Cli::try_parse_from(["ftlproxy-hostd"].iter().chain(arguments))
}

fn parsed_serve(arguments: &[&str]) -> Serve {
    match parsed(arguments).unwrap().command {
        Command::Serve(serve) => serve,
        Command::Snapshot { .. } => panic!("the arguments name the serve command"),
    }
}

#[test]
fn serving_takes_every_listener_repeated_and_leaves_the_render_node_and_log_optional() {
    let serve = parsed_serve(&[
        "serve",
        "--addr",
        "0.0.0.0:9900",
        "--addr",
        "[::1]:9901",
        "--unix",
        "/run/a.sock",
        "--vsock",
        "22598",
        "--vsock",
        "22599",
        "--allow-cid",
        "3",
        "--allow-cid",
        "4",
    ]);
    assert_eq!(
        serve.endpoints().collect::<Vec<_>>(),
        [
            Endpoint::Tcp("0.0.0.0:9900".parse().unwrap()),
            Endpoint::Tcp("[::1]:9901".parse().unwrap()),
            Endpoint::Unix("/run/a.sock".into()),
            Endpoint::Vsock { port: 22598 },
            Endpoint::Vsock { port: 22599 },
        ]
    );
    assert_eq!(serve.allow_cid, [3, 4]);
    assert_eq!((serve.render, serve.log_dir), (None, None));
}

#[test]
fn serving_needs_a_listener() {
    let error = parsed(&["serve", "--render", "/dev/dri/renderD128"])
        .err()
        .unwrap();
    assert_eq!(error.kind(), CliErrorKind::MissingRequiredArgument);
}

#[test]
fn vsock_ports_and_allowed_context_ids_need_each_other() {
    for arguments in [
        &["serve", "--vsock", "22598"][..],
        &["serve", "--addr", "127.0.0.1:0", "--allow-cid", "3"][..],
    ] {
        let error = parsed(arguments).err().unwrap();
        assert_eq!(
            error.kind(),
            CliErrorKind::MissingRequiredArgument,
            "{arguments:?}"
        );
    }
}

#[test]
fn a_tcp_listener_needs_an_ip_address() {
    let error = parsed(&["serve", "--addr", "localhost:9900"])
        .err()
        .unwrap();
    assert_eq!(error.kind(), CliErrorKind::ValueValidation);
}

#[test]
fn a_snapshot_leaves_the_render_node_optional() {
    let cli = parsed(&["snapshot", "--out", "a.json"]).unwrap();
    assert!(matches!(
        cli.command,
        Command::Snapshot { render: None, out } if out == Path::new("a.json")
    ));
}

#[test]
fn a_log_directory_below_a_file_is_named_as_uncreated() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("file");
    fs::write(&file, "").unwrap();
    let log_dir = file.join("log");
    let command = serve_tcp(
        dir.path().join("renderD128"),
        Some(log_dir.clone()),
        loopback(0),
    );
    let error = run(command).unwrap_err();
    assert!(
        matches!(&error, HostdFailed::LogUncreated { dir, .. } if *dir == log_dir),
        "{error:?}"
    );
}

#[test]
fn a_port_that_another_listener_holds_is_named_as_unbound() {
    let dir = tempfile::tempdir().unwrap();
    let holder = TcpListener::bind(loopback(0)).unwrap();
    let held = holder.local_addr().unwrap();
    let command = serve_tcp(dir.path().join("renderD128"), None, held);
    let error = run(command).unwrap_err();
    assert!(
        matches!(
            &error,
            HostdFailed::ListenerUnbound { endpoint, source }
                if *endpoint == Endpoint::Tcp(held) && source.kind() == ErrorKind::AddrInUse
        ),
        "{error:?}"
    );
}

#[test]
fn the_listeners_are_bound_all_or_none() {
    let dir = tempfile::tempdir().unwrap();
    let bound_first = dir.path().join("hostd.sock");
    let taken = dir.path().join("taken.sock");
    fs::write(&taken, "kept").unwrap();
    let error = run(Command::Serve(Serve {
        render: Some(dir.path().join("renderD128")),
        log_dir: None,
        addr: Vec::new(),
        unix: vec![bound_first.clone(), taken.clone()],
        vsock: Vec::new(),
        allow_cid: Vec::new(),
    }))
    .unwrap_err();
    assert!(
        matches!(&error, HostdFailed::ListenerUnbound { endpoint, .. } if *endpoint == Endpoint::Unix(taken.clone())),
        "{error:?}"
    );
    assert!(
        fs::symlink_metadata(&bound_first).is_err(),
        "the socket bound first is gone"
    );
    assert_eq!(fs::read_to_string(&taken).unwrap(), "kept");
}

#[test]
fn a_file_at_the_path_of_the_unix_socket_is_named_as_unbound() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("hostd.sock");
    fs::write(&socket, "").unwrap();
    let error = run(Command::Serve(Serve {
        render: Some(dir.path().join("renderD128")),
        log_dir: None,
        addr: Vec::new(),
        unix: vec![socket.clone()],
        vsock: Vec::new(),
        allow_cid: Vec::new(),
    }))
    .unwrap_err();
    assert!(
        matches!(
            &error,
            HostdFailed::ListenerUnbound { endpoint, source }
                if *endpoint == Endpoint::Unix(socket.clone()) && source.kind() == ErrorKind::AddrInUse
        ),
        "{error:?}"
    );
    assert!(socket.exists(), "the file that was there stays");
}

#[test]
fn a_missing_render_node_is_named_when_serving() {
    let dir = tempfile::tempdir().unwrap();
    let render = dir.path().join("renderD128");
    let error = run(serve_tcp(
        render.clone(),
        Some(dir.path().join("log")),
        loopback(0),
    ))
    .unwrap_err();
    assert!(
        matches!(
            &error,
            HostdFailed::RenderUnopened {
                render: named,
                source: LocalOpenError::NodeUnopened(_),
            } if *named == render
        ),
        "{error:?}"
    );
}

#[test]
fn a_missing_render_node_is_named_when_taking_a_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let render = dir.path().join("renderD128");
    let error = run(Command::Snapshot {
        render: Some(render.clone()),
        out: dir.path().join("snapshot.json"),
    })
    .unwrap_err();
    assert!(
        matches!(
            &error,
            HostdFailed::RenderUnopened {
                render: named,
                source: LocalOpenError::NodeUnopened(_),
            } if *named == render
        ),
        "{error:?}"
    );
}

#[test]
fn an_unwritten_snapshot_names_its_file_and_keeps_the_error_of_the_system() {
    let error = HostdFailed::SnapshotUnwritten {
        out: "/out/snapshot.json".into(),
        source: ErrorKind::NotFound.into(),
    };
    assert_eq!(
        error.to_string(),
        "cannot write the snapshot /out/snapshot.json"
    );
    let source = error
        .source()
        .and_then(|cause| cause.downcast_ref::<io::Error>());
    assert_eq!(source.map(io::Error::kind), Some(ErrorKind::NotFound));
}

#[test]
fn the_startup_warns_about_each_listener_that_other_machines_reach() {
    let dir = tempfile::tempdir().unwrap();
    let listeners = [
        Listener::tcp(loopback(0)).unwrap(),
        Listener::tcp((Ipv4Addr::UNSPECIFIED, 0).into()).unwrap(),
        Listener::unix(&dir.path().join("hostd.sock")).unwrap(),
    ];
    let render = Path::new("/dev/dri/renderD128");
    let startup = Startup::new(render, "0000:03:00.0", "stand-in", &listeners).to_string();
    assert!(startup.contains("/dev/dri/renderD128 (PCI 0000:03:00.0, DRM driver stand-in)"));
    for listener in &listeners {
        assert!(startup.contains(&listener.to_string()), "{startup}");
    }
    let remote = listeners[1].address();
    let warnings: Vec<&str> = startup
        .lines()
        .filter(|line| line.starts_with("Warning:"))
        .collect();
    assert_eq!(warnings.len(), 1, "{startup}");
    assert!(warnings[0].contains(&remote.to_string()), "{startup}");
    let Address::Tcp(TcpAddress::Socket(local)) = listeners[0].address() else {
        panic!("a TCP listener has a socket address");
    };
    assert!(
        startup.contains(&format!("--executor tcp:{local}")),
        "{startup}"
    );
}
