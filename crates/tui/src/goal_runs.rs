//! Questions of a goal while the user changes the session in the window.

use super::*;

/// The other session can't start, so this one goes on, and with it the way to the user.
#[tokio::test(flavor = "multi_thread")]
async fn a_goal_can_still_ask_after_another_session_could_not_start() {
    let (_dir, maker) = maker(vec![]);
    let apart = Arc::<Apart>::default();
    let program: Arc<dyn Program> = Arc::new(Works(maker.clone(), apart.clone()));
    let ready = begin(maker.config(None).unwrap(), Some(program.clone())).await.unwrap();
    let (app, mut running) = Running::new(ready);
    // Such as a saved one that is gone, or that another window has.
    assert!(another(&app, program, Some("gone".into())).await.is_err());
    let q = question("touch it", "The worker (item 2)");
    let answers = async {
        loop {
            if let Some(News::Ask(_, to)) = running.news.recv().await {
                let _ = to.send(link::Answered { answer: Answer::Yes, stops: None });
                return;
            }
        }
    };
    let answer = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::select! { a = apart.ask(&q) => a, () = async { answers.await; std::future::pending().await } => unreachable!() }
    });
    assert_eq!(answer.await.unwrap(), Answer::Yes);
}

/// Ctrl+C ends what is on top. That is the question of the goal, and the session has nothing to do with it.
#[tokio::test(flavor = "multi_thread")]
async fn a_no_with_ctrl_c_to_a_goal_does_not_stop_the_turn_of_the_session() {
    let (_dir, maker) = maker(vec![]);
    let apart = Arc::<Apart>::default();
    let program: Arc<dyn Program> = Arc::new(Works(maker, apart.clone()));
    let mut d = Desk::with(vec![Does::Hangs("I think")], |_| Some(program)).await;
    d.says("go");
    d.until("I think").await;
    let asks = tokio::spawn(async move { apart.ask(&question("touch it", "The worker (item 2)")).await });
    d.until("The worker (item 2)").await;
    d.quiet().await;
    d.key(KeyCode::Char('c'), KeyModifiers::CONTROL);
    let answer = asks.await.unwrap();
    let end = Instant::now() + Duration::from_secs(2);
    while Instant::now() < end {
        d.look();
        if let Ok(Some(n)) = tokio::time::timeout(Duration::from_millis(50), d.news.recv()).await {
            d.app.hear(n);
        }
    }
    assert!(answer == Answer::No && d.app.busy.is_some(), "{answer:?}, and the turn is over:\n{}", d.look());
}
