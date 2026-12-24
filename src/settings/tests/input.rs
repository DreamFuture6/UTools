use super::*;

#[test]
fn capture_handoff_keeps_gestures_paused_until_ocr_closes() {
    assert!(!Selection::active());
    let capture = Selection::begin();
    assert!(Selection::active());
    let ocr = Selection::begin();
    drop(capture);
    assert!(Selection::active());
    drop(ocr);
    assert!(!Selection::active());
}

#[test]
fn kvm_updates_share_the_hotkey_pipe() -> Result<()> {
    let (input, output) = io::pipe()?;
    send(&output, Reply::Kvm(kvm::State::default()))?;
    send(&output, Reply::Keys(vec![true]))?;
    drop(output);
    let mut replies = receive(input);
    assert!(matches!(replies.next(), Some(Reply::Kvm(_))));
    assert!(matches!(replies.next(), Some(Reply::Keys(keys)) if keys == [true]));
    Ok(())
}
