use super::exec_to_command;

#[test]
fn keys_within_words() {
    let exec = "/usr/bin/foo --option=%f";
    let paths = ["file1"];
    let commands = exec_to_command(exec, "keys_within_words", None, &paths, None)
        .expect("Should parse valid exec");

    assert_eq!(1, commands.len());
    let command = commands.first().unwrap();

    assert_eq!("/usr/bin/foo", command.get_program().to_str().unwrap());
    assert_eq!(
        "--option=file1",
        command.get_args().next().unwrap().to_str().unwrap()
    );
}

#[test]
fn no_path_f_field_code() {
    let exec = "/usr/bin/foo %f";
    let paths: [&str; 0] = [];
    let commands = exec_to_command(exec, "no_path_f_field_code", None, &paths, None)
        .expect("Should parse valid exec");

    assert_eq!(1, commands.len());
    let command = commands.first().unwrap();

    assert_eq!("/usr/bin/foo", command.get_program().to_str().unwrap());
    assert_eq!(0, command.get_args().len());
}

#[test]
fn one_path_f_field_code() {
    let exec = "/usr/bin/foo %f";
    let paths = ["file1"];
    let commands = exec_to_command(exec, "one_path_f_field_code", None, &paths, None)
        .expect("Should parse valid exec");

    assert_eq!(1, commands.len());
    let command = commands.first().unwrap();

    assert_eq!("/usr/bin/foo", command.get_program().to_str().unwrap());
    assert_eq!(
        "file1",
        command.get_args().next().unwrap().to_str().unwrap()
    );
}

#[test]
#[allow(non_snake_case)]
fn one_path_F_field_code() {
    let exec = "/usr/bin/cosmic-term -w %F";
    let paths = ["/home/user"];
    let commands = exec_to_command(exec, "one_path_F_field_code", None, &paths, None)
        .expect("Should parse valid exec");

    assert_eq!(1, commands.len());
    let command = commands.first().unwrap();
    let mut args = command.get_args();

    assert_eq!(
        "/usr/bin/cosmic-term",
        command.get_program().to_str().unwrap()
    );
    assert_eq!("-w", args.next().unwrap().to_str().unwrap());
    assert_eq!(paths[0], args.next().unwrap().to_str().unwrap());
}

#[test]
fn one_path_u_field_code() {
    let exec = "/usr/bin/cosmic-term -w %u";
    let paths = ["/home/user"];
    let commands = exec_to_command(exec, "one_path_u_field_code", None, &paths, None)
        .expect("Should parse valid exec");

    assert_eq!(1, commands.len());
    let command = commands.first().unwrap();
    let mut args = command.get_args();

    assert_eq!(
        "/usr/bin/cosmic-term",
        command.get_program().to_str().unwrap()
    );
    assert_eq!("-w", args.next().unwrap().to_str().unwrap());
    assert_eq!(paths[0], args.next().unwrap().to_str().unwrap());
}

#[test]
#[allow(non_snake_case)]
fn one_path_U_field_code() {
    let exec = "/usr/bin/rmrfbye %U";
    let paths = ["/"];
    let commands = exec_to_command(exec, "one_path_U_field_code", None, &paths, None)
        .expect("Should parse valid exec");

    assert_eq!(1, commands.len());
    let command = commands.first().unwrap();

    assert_eq!("/usr/bin/rmrfbye", command.get_program().to_str().unwrap());
    assert_eq!("/", command.get_args().next().unwrap().to_str().unwrap());
}

#[test]
fn mult_path_f_field_code() {
    let exec = "/usr/games/ppsspp %f";
    let paths = [
        "/usr/share/games/psp/miku.iso",
        "/usr/share/games/psp/eternia.iso",
    ];
    let commands = exec_to_command(exec, "mult_path_f_field_code", None, &paths, None)
        .expect("Should parse valid exec");

    assert_eq!(paths.len(), commands.len());
    for (command, path) in commands.into_iter().zip(paths.iter()) {
        assert_eq!("/usr/games/ppsspp", command.get_program().to_str().unwrap());

        assert_eq!(1, command.get_args().len());
        let command_path = command.get_args().next().unwrap();
        assert_eq!(*path, command_path.to_str().unwrap());
    }
}

#[test]
#[allow(non_snake_case)]
fn mult_path_F_field_code() {
    let exec = "/usr/games/gzdoom %F";
    let paths = [
        "/usr/share/games/doom2/hr.wad",
        "/usr/share/games/doom2/hrmus.wad",
    ];
    let commands = exec_to_command(exec, "mult_path_F_field_code", None, &paths, None)
        .expect("Should parse valid exec");

    assert_eq!(1, commands.len());
    let command = commands.first().unwrap();

    assert_eq!("/usr/games/gzdoom", command.get_program().to_str().unwrap());
    assert!(
        paths
            .iter()
            .zip(command.get_args())
            .all(|(&expected, actual)| expected == actual.to_string_lossy())
    );
}

#[test]
fn mult_path_u_field_code() {
    let exec = "/usr/bin/cosmic_browser %u";
    let paths = [
        "file:///home/josh/Books/osstep.pdf",
        "https://redox-os.org/",
        "https://system76.com/",
    ];
    let commands = exec_to_command(exec, "mult_path_u_field_code", None, &paths, None)
        .expect("Should parse valid exec");

    assert_eq!(paths.len(), commands.len());
    for (command, path) in commands.into_iter().zip(paths.iter()) {
        assert_eq!(
            "/usr/bin/cosmic_browser",
            command.get_program().to_str().unwrap()
        );

        assert_eq!(1, command.get_args().len());
        let command_path = command.get_args().next().unwrap();
        assert_eq!(*path, command_path.to_str().unwrap());
    }
}

#[test]
#[allow(non_snake_case)]
fn mult_path_U_field_code() {
    let exec = "/usr/bin/mpv %U";
    let paths = [
        "frieren01.mkv",
        "rtmp://example.org/this/video/doesnt/exist.avi",
    ];
    let commands = exec_to_command(exec, "mult_path_U_field_code", None, &paths, None)
        .expect("Should parse valid exec");

    assert_eq!(1, commands.len());
    let command = commands.first().unwrap();
    assert_eq!(paths.len(), command.get_args().count());

    assert_eq!("/usr/bin/mpv", command.get_program().to_str().unwrap());
    assert!(
        paths
            .iter()
            .zip(command.get_args())
            .all(|(&expected, actual)| expected == actual.to_string_lossy())
    );
}

#[test]
fn flatpak_style_exec() {
    // Tests args before field codes
    let exec = "/usr/bin/flatpak run --branch=stable --command=ferris --file-forwarding org.joshfake.ferris @@u %U";
    let args = [
        "run",
        "--branch=stable",
        "--command=ferris",
        "--file-forwarding",
        "org.joshfake.ferris",
        "@@u",
    ];
    let paths = ["file1.rs", "file2.rs"];
    let commands = exec_to_command(exec, "flatpak_style_exec", None, &paths, None)
        .expect("Should parse valid exec");

    assert_eq!(1, commands.len());
    let command = commands.first().unwrap();
    assert_eq!(args.len() + paths.len(), command.get_args().count());

    assert_eq!("/usr/bin/flatpak", command.get_program().to_str().unwrap());
    assert!(
        args.iter()
            .chain(paths.iter())
            .zip(command.get_args())
            .all(|(&expected, actual)| expected == actual.to_string_lossy())
    );
}

#[test]
fn multiple_field_codes() {
    // Tests that only one field code is used rather than passing paths to each field code
    let exec = "/usr/games/roguelike %U %f";
    let paths = [
        "file:///usr/share/games/roguelike/mods/mod1",
        "file:///usr/share/games/roguelike/mods/mod2",
    ];
    let commands = exec_to_command(exec, "multiple_field_codes", None, &paths, None)
        .expect("Should parse valid exec");

    assert_eq!(1, commands.len());
    let command = commands.first().unwrap();

    assert_eq!(
        "/usr/games/roguelike",
        command.get_program().to_str().unwrap()
    );
    assert!(
        paths
            .iter()
            .zip(command.get_args())
            .all(|(&expected, actual)| expected == actual.to_string_lossy())
    );
}

#[test]
fn sandwiched_field_code() {
    // Tests that arguments before and after the field code works
    // (Borrowed from KDE because someone had this exact line in an issue)
    let exec = "/usr/bin/flatpak run --branch=stable --arch=x86_64 --command=okular --file-forwarding org.kde.okular @@u %U @@";
    let args_leading = [
        "run",
        "--branch=stable",
        "--arch=x86_64",
        "--command=okular",
        "--file-forwarding",
        "org.kde.okular",
        "@@u",
    ];
    let paths = ["rust_game_dev.pdf", "superhero_ferris.epub"];
    let args_trailing = ["@@"];
    let commands = exec_to_command(exec, "sandwiched_field_code", None, &paths, None)
        .expect("Should parse valid exec");

    assert_eq!(1, commands.len());
    let command = commands.first().unwrap();
    assert_eq!(
        args_leading.len() + paths.len() + args_trailing.len(),
        command.get_args().len()
    );

    assert_eq!("/usr/bin/flatpak", command.get_program().to_str().unwrap());
    assert!(
        args_leading
            .iter()
            .chain(paths.iter())
            .chain(args_trailing.iter())
            .zip(command.get_args())
            .all(|(&expected, actual)| expected == actual.to_string_lossy())
    );
}

#[test]
fn default_app_edit_keeps_everything_else() {
    let mime: super::Mime = "image/png".parse().unwrap();
    let text = "# c\n[Default Applications]\nimage/png=a.desktop;\ntext/x=b.desktop;\n\n[Added Associations]\nimage/png=z.desktop;\n";
    assert_eq!(
        super::with_default_app(text, &mime, "n.desktop"),
        text.replace("image/png=a.desktop;", "image/png=n.desktop;")
    );
    let text = "[Default Applications]\ntext/x=b.desktop;\n\n[Added Associations]\n";
    assert_eq!(
        super::with_default_app(text, &mime, "n.desktop"),
        "[Default Applications]\ntext/x=b.desktop;\nimage/png=n.desktop;\n\n[Added Associations]\n"
    );
    assert_eq!(
        super::with_default_app("", &mime, "n.desktop"),
        "[Default Applications]\nimage/png=n.desktop;\n"
    );
}

#[test]
fn mime_comment_is_the_untranslated_description() {
    let xml = r#"<mime-type type="image/png"><comment>PNG image</comment>
            <comment xml:lang="de">PNG-Bild</comment></mime-type>"#;
    assert_eq!(super::xml_comment(xml).as_deref(), Some("PNG image"));
    assert_eq!(super::xml_comment("<mime-type/>"), None);
}

#[cfg(feature = "desktop")]
mod open_with {
    use super::super::test_support::{SEED, Sandbox, run_child_scenarios};
    use super::super::{Mime, MimeApp, MimeAppCache};
    use std::cell::Cell;
    use std::io;
    use std::path::Path;

    fn app() -> MimeApp {
        MimeApp::for_test("viewer-two", "Viewer Two", &[])
    }

    /// Launches `app` as the "Open with" dialog does, then saves what it says to save.
    fn open_with(
        app: &MimeApp,
        mime: &Mime,
        path: &Path,
        make_default: bool,
        spawn: impl FnOnce(&mut std::process::Command) -> io::Result<()>,
    ) -> io::Result<()> {
        if let Some(mime) = app.open(mime, path, make_default, spawn)? {
            MimeAppCache::save_default(&mime, &app.id);
        }
        Ok(())
    }

    fn png() -> Mime {
        "image/png".parse().unwrap()
    }

    /// Runs every `sandboxed_child_` scenario, here and in `app`.
    #[test]
    fn open_with_scenarios_pass_with_private_xdg_directories() {
        run_child_scenarios(19);
    }

    #[test]
    #[ignore = "runs only in the child process that its parent test starts"]
    fn sandboxed_child_checkbox_on_writes_default_and_keeps_the_rest() {
        let Some(sandbox) = Sandbox::new() else {
            return;
        };
        let launched = Cell::new(false);
        open_with(&app(), &png(), Path::new("a.png"), true, |command| {
            assert_eq!(command.get_program(), "/usr/bin/viewer-two");
            launched.set(true);
            Ok(())
        })
        .unwrap();
        assert!(launched.get());
        let list = sandbox.list();
        assert!(list.contains("image/png=viewer-two.desktop"), "{list}");
        assert!(list.contains("# my own comment"), "{list}");
        assert!(list.contains("text/plain=other.desktop;"), "{list}");
        assert!(list.contains("application/pdf=viewer.desktop"), "{list}");
    }

    #[test]
    #[ignore = "runs only in the child process that its parent test starts"]
    fn sandboxed_child_checkbox_off_writes_nothing() {
        let Some(sandbox) = Sandbox::new() else {
            return;
        };
        open_with(&app(), &png(), Path::new("a.png"), false, |_| Ok(())).unwrap();
        assert_eq!(sandbox.list(), SEED);
    }

    /// Applications as installed on a system: viewers for PNG and plain text, and one
    /// that declares no type at all.
    fn installed() -> Option<Sandbox> {
        let sandbox = Sandbox::new()?;
        sandbox.install_app("image-viewer", "image/png;");
        sandbox.install_app("text-editor", "text/plain;");
        sandbox.install_app("chosen", "");
        Some(sandbox)
    }

    /// Chooses "chosen" with the checkbox on, then checks what double click (the first
    /// cached app) and the details pane dropdown (the position of the default) read then.
    fn assert_becomes_default(mime: &Mime) {
        let cache = MimeAppCache::new();
        let chosen = cache
            .apps()
            .iter()
            .find(|app| app.id == "chosen")
            .cloned()
            .expect("fixture app");
        open_with(&chosen, mime, Path::new("file"), true, |_| Ok(())).unwrap();

        let cache = MimeAppCache::new();
        let first = cache.get(mime).first().expect("an app for the type");
        assert_eq!(first.id, "chosen");
        assert!(first.is_default(mime));
        let dropdown = cache.get_apps_for_mime(mime, false);
        assert_eq!(
            dropdown.iter().position(|(app, _)| app.is_default(mime)),
            Some(0)
        );
    }

    #[test]
    #[ignore = "runs only in the child process that its parent test starts"]
    fn sandboxed_child_new_default_is_used_for_a_declared_type() {
        let Some(_sandbox) = installed() else {
            return;
        };
        assert_eq!(MimeAppCache::new().get(&png())[0].id, "image-viewer");
        assert_becomes_default(&png());
    }

    #[test]
    #[ignore = "runs only in the child process that its parent test starts"]
    fn sandboxed_child_new_default_is_used_for_a_type_no_app_declares() {
        let Some(_sandbox) = installed() else {
            return;
        };
        // A subtype of text/plain that none of the fixtures lists
        let log: Mime = "text/x-log".parse().unwrap();
        assert!(
            crate::mime_icon::parent_mime_types(&log)
                .is_some_and(|parents| parents.contains(&mime_guess::mime::TEXT_PLAIN))
        );
        assert!(MimeAppCache::new().get(&log).is_empty());
        assert_becomes_default(&log);
    }

    #[test]
    #[ignore = "runs only in the child process that its parent test starts"]
    fn sandboxed_child_failed_launch_writes_nothing() {
        let Some(sandbox) = Sandbox::new() else {
            return;
        };
        let result = open_with(&app(), &png(), Path::new("a.png"), true, |_| {
            Err(io::Error::other("no such program"))
        });
        assert!(result.is_err());
        assert_eq!(sandbox.list(), SEED);

        let mut broken = app();
        broken.exec = None;
        let result = open_with(&broken, &png(), Path::new("a.png"), true, |_| Ok(()));
        assert!(result.is_err());
        assert_eq!(sandbox.list(), SEED);
    }
}

#[test]
fn a_repeated_item_and_the_folder_are_filled_in() {
    let exec =
        r#"gpg --passphrase "" --output %f.gpg --comment 100%% --homedir %d/.gnupg --encrypt %f"#;
    let commands = exec_to_command(
        exec,
        "Encrypt",
        None,
        &["/home/me/a b.txt", "/home/me/c.txt"],
        Some(std::path::Path::new("/home/me")),
    )
    .expect("Should parse valid exec");

    let args: Vec<Vec<_>> = commands
        .iter()
        .map(|command| {
            command
                .get_args()
                .map(|arg| arg.to_str().unwrap())
                .collect()
        })
        .collect();
    let expected = |path, output| {
        vec![
            "--passphrase",
            "",
            "--output",
            output,
            "--comment",
            "100%",
            "--homedir",
            "/home/me/.gnupg",
            "--encrypt",
            path,
        ]
    };
    assert_eq!(
        args,
        [
            expected("/home/me/a b.txt", "/home/me/a b.txt.gpg"),
            expected("/home/me/c.txt", "/home/me/c.txt.gpg"),
        ]
    );
}

#[test]
fn launchers_do_not_get_the_folder() {
    let commands = exec_to_command("/usr/bin/foo %d %f", "Foo", None, &["file1"], None)
        .expect("Should parse valid exec");

    assert_eq!(1, commands.len());
    assert!(commands[0].get_args().eq(["file1"]));
}
