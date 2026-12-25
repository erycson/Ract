//! What the client does with a file it did not ask for, and with a change its tree does not have. The server here is a
//! stand-in that sends them by hand.

use std::net::TcpListener;
use std::thread;
use std::time::{Duration, Instant};

use ract_client::Client;
use ract_net::Link;
use ract_remote::tree::{Insert, Node, NodeId, Op, TreeBuilder, TreeSender, TreeUpdate};
use ract_remote::{encode, ChunkOf, PointerMode, Resume, ServerMsg, Token, TOKEN_BYTES};

/// The client, once its poll has given an error for one of `messages`, which are sent right after the welcome, and the error.
fn refused(pointer: PointerMode, messages: Vec<ServerMsg>) -> (Client, String) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("an ephemeral loopback port");
    let addr = listener.local_addr().expect("the listener's address");
    thread::spawn(move || {
        let (stream, _) = listener.accept().expect("a client");
        let mut link = Link::accept(stream).expect("a handshake");
        while link.recv().expect("a hello").is_none() {
            thread::sleep(Duration::from_millis(1));
        }
        let token = Token(vec![1; TOKEN_BYTES]);
        let welcome = ServerMsg::Welcome { token, resume: Resume::New, input_seq: 0, pointer };
        link.queue(encode(&welcome).expect("a welcome"));
        messages.iter().for_each(|msg| link.queue(encode(msg).expect("a message")));
        while link.service().is_ok() && link.recv().is_ok() {
            thread::sleep(Duration::from_millis(1));
        }
    });
    let mut client = Client::start(addr, 400, 300, 1.0, Default::default());
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if let Err(e) = client.poll() {
            return (client, e);
        }
        thread::sleep(Duration::from_millis(1));
    }
    panic!("the client took it all");
}

#[test]
fn a_file_nobody_asked_for_is_refused() {
    let (_, error) = refused(PointerMode::Events, vec![ServerMsg::AssetBytes { digest: [3; 32], data: vec![1, 2, 3] }]);
    assert!(error.contains("not asked"), "{error}");
}

#[test]
fn a_piece_of_a_file_nobody_asked_for_is_refused_before_it_is_kept() {
    let piece = ServerMsg::Chunk { of: ChunkOf::Asset([3; 32]), total: 1 << 20, data: vec![0; 16] };
    let (_, error) = refused(PointerMode::Events, vec![piece]);
    assert!(error.contains("not asked"), "{error}");
}

/// `TreeStore` has the tests of all that an update can get wrong. Here one of them comes as a server would send it.
#[test]
fn a_change_the_tree_does_not_have_ends_the_connection_and_leaves_the_screen() {
    let mut builder = TreeBuilder::new();
    let style = builder.style(&aura_layout::Style::default());
    builder.open();
    builder.leaf(Node::Span { style, text: "shown".into() });
    builder.close(Node::Fragment);
    let first = TreeSender::default().update(&mut builder.finish(), 0).expect("a tree within the limits").expect("a screen");
    let style = first.styles[0].0;
    let shown = |text: &str| Node::Span { style, text: text.into() };
    let splice = |insert| Op::Splice { parent: NodeId(1), at: 0, remove: 0, insert };
    let bad = [
        Op::Content { id: NodeId(9), node: shown("x") },
        splice(vec![Insert::Moved(NodeId(1))]),
        splice(vec![Insert::Moved(NodeId(2))]),
        splice(vec![Insert::New(1)]),
    ];
    for op in bad {
        let ops = vec![Op::Content { id: NodeId(2), node: shown("half") }, op];
        let second = TreeUpdate { seq: first.seq + 1, reset: false, styles: Vec::new(), nodes: Vec::new(), ops, ..first.clone() };
        let messages = vec![ServerMsg::Tree(first.clone()), ServerMsg::Tree(second.clone())];
        let (client, error) = refused(PointerMode::Tree, messages);
        assert!(error.contains("tree"), "{error}");
        let store = client.tree().expect("a screen").store();
        assert_eq!(store.node(NodeId(2)), Some(&shown("shown")), "{second:?}");
    }
}
