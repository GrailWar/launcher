use super::*;
use tokio::io::duplex;

pub(super) fn sample() -> View {
    View {
        enabled: true,
        config: Config {
            application_id: "100000000000000001".into(),
            ..Config::default()
        },
        state: State::Playing { started: 123456 },
        online: Online::new(1, 128, 3),
    }
}
#[test]
fn privacy_and_config() {
    assert!(!Config::default().valid());
    let mut v = sample();
    assert!(v.active());
    assert_eq!(v.activity()["state"], "[1/128] игроков онлайн");
    assert_eq!(v.activity()["details"], "На сервере GrailWar");
    assert_eq!(v.activity()["buttons"][0]["url"], PLAY_URL);
    assert_eq!(v.activity()["buttons"][0]["label"], "Играть");
    assert_eq!(v.activity()["assets"]["large_image"], "grailwar");
    v.state = State::Connecting;
    v.online = None;
    assert!(v.activity().get("timestamps").is_none());
    assert!(v.activity().get("state").is_none());
    assert!(
        Online::new(0, 0, 0).is_none()
            && Online::new(90, 80, 0).is_none()
            && Online::new(5, 6, 60).is_none()
    );
    assert_eq!(Online::new(0, 64, 1).unwrap().numbers(), Some((0, 64)));
    v.config.interval_secs = 0;
    assert_eq!(v.config.interval(), Duration::from_secs(20));
    v.config.large_image = "https://untrusted".into();
    assert!(!v.active());
}
#[tokio::test]
async fn fragmented_ping_ack_handoff_and_clear() {
    let (mut server, client) = duplex(8192);
    let mut d = Decoder::default();
    let v = sample();
    let (tx, mut rx) = watch::channel(v.clone());
    let (s, mut state) = watch::channel(Status::Searching);
    let task =
        tokio::spawn(async move { serve(client, &mut rx, &s, &v.config.application_id).await });
    let (op, handshake) = d.next(&mut server).await.unwrap();
    assert_eq!(op, 0);
    assert_eq!(handshake["v"], 1);
    write(&mut server, 1, &json!({"evt":"READY"}))
        .await
        .unwrap();
    let (_, msg) = d.next(&mut server).await.unwrap();
    assert_eq!(msg["args"]["activity"]["timestamps"]["start"], 123456);
    server.write_all(&[3, 0]).await.unwrap();
    tx.send_modify(|v| v.state = State::Launcher);
    server
        .write_all(&[0, 0, 2, 0, 0, 0, b'{', b'}'])
        .await
        .unwrap();
    assert_eq!(d.next(&mut server).await.unwrap().0, 4);
    write(&mut server, 1, &json!({"cmd":"SET_ACTIVITY","nonce":"1"}))
        .await
        .unwrap();
    timeout(IO_TIMEOUT, state.changed()).await.unwrap().unwrap();
    assert_eq!(*state.borrow(), Status::Connected);
    let (_, launcher) = timeout(Duration::from_secs(6), d.next(&mut server))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(launcher["args"]["activity"]["details"], "В лаунчере");
    assert!(launcher["args"]["activity"].get("timestamps").is_none());
    tx.send_modify(|v| v.enabled = false);
    let (_, clear) = d.next(&mut server).await.unwrap();
    assert_eq!(clear["args"]["activity"], Value::Null);
    task.await.unwrap().unwrap();
}
#[tokio::test]
async fn bad_frame_and_eof() {
    let (mut a, mut b) = duplex(32);
    a.write_all(&[1, 0, 0, 0, 255, 255, 255, 255])
        .await
        .unwrap();
    assert!(Decoder::default().next(&mut b).await.is_err());
    drop(a);
    assert!(Decoder::default().next(&mut b).await.is_err());
}
