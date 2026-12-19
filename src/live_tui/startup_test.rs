use super::*;

#[test]
fn offline_startup_frame_matches_native_key_oracle() {
    let path = std::env::temp_dir().join(format!("ovvu-offline-startup-{}", std::process::id()));
    let mut runtime = Runtime::default();
    let session = runtime.create_draft(&path).unwrap();
    let mut view = View {
        screen: Screen::new(120, 40).unwrap(),
        transcript: Transcript::default(),
        editor: Editor::default(),
        shell: Shell::with_detail(Detail::Compact),
        failure: None,
        pending: None,
        history: 0,
        cursor: Default::default(),
        model: None,
        effort: Default::default(),
    };
    view.shell.path(session, &path);
    view.replay(&mut runtime, session).unwrap();
    let mut wire = Vec::new();
    view.draw(Phase::Idle, None, &mut wire).unwrap();
    assert!(
        wire.windows(b"Ctrl+P Help".len())
            .any(|x| x == b"Ctrl+P Help")
    );
    view.editor.insert("z").unwrap();
    view.draw(Phase::Idle, None, &mut wire).unwrap();
    let marker = b"\x1b[37;7H\x1b[0;90mz";
    assert!(wire.windows(marker.len()).any(|x| x == marker));
    runtime.close(session).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"LOGVYR\x01\0");
    std::fs::remove_file(path).unwrap();
}
