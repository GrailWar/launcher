use super::tests::sample;
use super::*;
#[tokio::test]
async fn nonactive_never_connects() {
    let (tx, rx) = watch::channel(View {
        enabled: true,
        ..Default::default()
    });
    let (state, mut observe) = watch::channel(Status::Searching);
    let runner = tokio::spawn(run_with(rx, state, || async {
        panic!("Disabled presence must never contact IPC");
        #[allow(unreachable_code)]
        None::<tokio::io::DuplexStream>
    }));
    observe
        .wait_for(|s| *s == Status::Unconfigured)
        .await
        .unwrap();
    tx.send_modify(|v| {
        v.config = sample().config;
        v.enabled = false;
    });
    observe.wait_for(|s| *s == Status::Disabled).await.unwrap();
    drop(tx);
    timeout(IO_TIMEOUT, runner).await.unwrap().unwrap();
}
#[tokio::test]
async fn rejected_handshake_is_not_connected() -> Result<()> {
    let (mut fake, client) = tokio::io::duplex(8192);
    let v = sample();
    let (_tx, mut rx) = watch::channel(v.clone());
    let (state, observe) = watch::channel(Status::Searching);
    let runner =
        tokio::spawn(async move { serve(client, &mut rx, &state, &v.config.application_id).await });
    let _ = Decoder::default().next(&mut fake).await?;
    write(&mut fake, 1, &json!({"evt":"ERROR","data":{"code":4000}})).await?;
    assert!(timeout(IO_TIMEOUT, runner).await??.is_err());
    assert_eq!(*observe.borrow(), Status::Rejected);
    Ok(())
}
#[cfg(windows)]
#[tokio::test]
async fn windows_pipe_disconnect_restart_preserves_timer_and_forgets_stale_counts() -> Result<()> {
    use tokio::net::windows::named_pipe::ServerOptions;
    // Dedicated test namespace. This can neither reach Discord nor bind its real pipe.
    let prefix = format!(r"\\?\pipe\gw-test-ipc-{}-", std::process::id());
    let name = format!("{prefix}7");
    let server = || {
        ServerOptions::new()
            .first_pipe_instance(true)
            .max_instances(1)
            .reject_remote_clients(true)
            .create(&name)
    };
    let mut pipe = server()?;
    let mut v = sample();
    v.online = Online::new(0, 128, 59);
    let (tx, rx) = watch::channel(v);
    let (state, mut observer) = watch::channel(Status::Searching);
    let task = tokio::spawn(run_with(rx, state, move || {
        std::future::ready(open_windows(&prefix))
    }));
    let mut decoder = Decoder::default();
    timeout(IO_TIMEOUT, pipe.connect()).await??;
    assert_eq!(decoder.next(&mut pipe).await?.0, 0);
    write(&mut pipe, 1, &json!({"evt":"READY"})).await?;
    let (_, msg) = decoder.next(&mut pipe).await?;
    assert_eq!(msg["args"]["activity"]["state"], "[0/128] игроков онлайн");
    write(&mut pipe, 1, &json!({"cmd":"SET_ACTIVITY","nonce":"wrong"})).await?;
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(*observer.borrow(), Status::Searching);
    write(
        &mut pipe,
        1,
        &json!({"cmd":"SET_ACTIVITY","nonce":msg["nonce"]}),
    )
    .await?;
    timeout(IO_TIMEOUT, observer.wait_for(|s| *s == Status::Connected)).await??;
    drop(pipe);
    timeout(IO_TIMEOUT, observer.wait_for(|s| *s == Status::Searching)).await??;
    let mut pipe = server()?;
    timeout(Duration::from_secs(8), pipe.connect()).await??;
    assert_eq!(decoder.next(&mut pipe).await?.0, 0);
    write(&mut pipe, 1, &json!({"evt":"READY"})).await?;
    let (_, msg) = decoder.next(&mut pipe).await?;
    let a = &msg["args"]["activity"];
    assert_eq!(a["timestamps"]["start"], 123456);
    assert!(a.get("state").is_none());
    write(
        &mut pipe,
        1,
        &json!({"cmd":"SET_ACTIVITY","nonce":msg["nonce"]}),
    )
    .await?;
    timeout(IO_TIMEOUT, observer.wait_for(|s| *s == Status::Connected)).await??;
    tx.send_modify(|v| v.enabled = false);
    let (_, clear) = timeout(IO_TIMEOUT, decoder.next(&mut pipe)).await??;
    assert_eq!(clear["args"]["activity"], Value::Null);
    timeout(IO_TIMEOUT, observer.wait_for(|s| *s == Status::Disabled)).await??;
    drop(tx);
    timeout(IO_TIMEOUT, task).await??;
    Ok(())
}
