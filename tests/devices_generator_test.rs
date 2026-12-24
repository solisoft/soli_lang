//! `soli generate devices` / `client` / `app_links` smoke tests.

use std::fs;
use std::path::Path;

use solilang::scaffold::{
    create_app_links, create_client, create_devices, create_offline, AppLinksOptions, ClientOptions,
};

fn make_app_skeleton(root: &Path) {
    for sub in [
        "app/controllers",
        "app/models",
        "app/views",
        "app/helpers",
        "config",
    ] {
        fs::create_dir_all(root.join(sub)).unwrap();
    }
    fs::write(root.join("config/routes.sl"), "# routes\n").unwrap();
}

#[test]
fn create_devices_writes_model_controller_and_routes() {
    let dir = tempfile::tempdir().unwrap();
    make_app_skeleton(dir.path());

    create_devices(dir.path().to_str().unwrap()).expect("generate devices");

    assert!(dir.path().join("app/models/device.sl").exists());
    assert!(dir
        .path()
        .join("app/controllers/devices_controller.sl")
        .exists());
    assert!(dir.path().join("app/helpers/devices_helper.sl").exists());

    let migrations: Vec<_> = fs::read_dir(dir.path().join("db/migrations"))
        .unwrap()
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    assert!(
        migrations.iter().any(|n| n.contains("create_devices")),
        "missing create_devices migration: {migrations:?}"
    );

    let routes = fs::read_to_string(dir.path().join("config/routes.sl")).unwrap();
    assert!(routes.contains("devices#create"));
    assert!(routes.contains("devices#destroy"));
    // The shells send `Origin` with their token POST: nothing exempts the
    // route from the same-origin gate, which is what keeps another site from
    // registering its device for this user.
    assert!(!routes.contains("skip_csrf("), "{routes}");
    let controller =
        fs::read_to_string(dir.path().join("app/controllers/devices_controller.sl")).unwrap();
    // The signed-in user as the middleware left it (two-factor, deactivation),
    // not the session's raw id.
    assert!(
        controller.contains("let user = req[\"current_user\"] rescue nil"),
        "{controller}"
    );
    // (Named in a comment; never called.)
    assert!(!controller.contains("= current_user()"), "{controller}");
    assert!(
        !controller.contains("session_get(\"user_id\")"),
        "{controller}"
    );

    // The controller stands without the auth scaffold: an app with its own
    // sign-in generates devices too, and must not call a helper it lacks.
    assert!(
        !controller.contains("auth_credential_kept?") && !controller.contains("auth_own_session?"),
        "{controller}"
    );
    // The model names itself, for the auth scaffold's password reset.
    let model = fs::read_to_string(dir.path().join("app/models/device.sl")).unwrap();
    assert!(
        model.contains("const PUSH_DEVICES_MODEL = \"Device\""),
        "{model}"
    );

    // What the scaffold deletes, it deletes: `destroy` is not a model
    // method (it raises now; it used to answer nil and leave the row).
    assert!(!controller.contains(".destroy("), "{controller}");
    assert!(!model.contains(".destroy("), "{model}");

    // A model from an earlier run of the generator is given its name; an
    // app's own Device model is left as it is.
    let path = dir.path().join("app/models/device.sl");
    fs::write(
        &path,
        model.replace("const PUSH_DEVICES_MODEL = \"Device\"\n\n", ""),
    )
    .unwrap();
    create_devices(dir.path().to_str().unwrap()).expect("upgrade");
    assert_eq!(fs::read_to_string(&path).unwrap(), model);
    // ... also when a comment above the class quotes its header.
    let quoting = model
        .replace("const PUSH_DEVICES_MODEL = \"Device\"\n\n", "")
        .replace(
            "class Device < Model",
            "# was `class Device < Model` before\nclass Device < Model",
        );
    fs::write(&path, &quoting).unwrap();
    create_devices(dir.path().to_str().unwrap()).expect("upgrade past a comment");
    let upgraded = fs::read_to_string(&path).unwrap();
    assert!(
        upgraded.contains(
            "# was `class Device < Model` before\nconst PUSH_DEVICES_MODEL = \"Device\"\n\nclass Device < Model"
        ),
        "{upgraded}"
    );
    // An app's own Device model is not this generator's to build on.
    let own = "class Device < Model\n  # a sensor of the fleet\nend\n";
    fs::write(&path, own).unwrap();
    let refused = create_devices(dir.path().to_str().unwrap()).unwrap_err();
    assert!(refused.contains("is not the model"), "{refused}");
    assert_eq!(fs::read_to_string(&path).unwrap(), own);
    fs::write(&path, &model).unwrap();

    // Idempotent
    create_devices(dir.path().to_str().unwrap()).expect("second run");
}

#[test]
fn create_client_android_writes_manifest() {
    let dir = tempfile::tempdir().unwrap();
    make_app_skeleton(dir.path());

    let opts = ClientOptions {
        platform: "android".into(),
        url: "https://app.example.com/".into(),
        package_id: "net.example.demo".into(),
        scheme: "demo".into(),
        app_name: "Demo".into(),
        team_id: "TEAM".into(),
        fcm: false,
        folder: dir.path().to_str().unwrap().into(),
    };
    create_client(&opts).expect("generate android client");

    let manifest =
        fs::read_to_string(dir.path().join("clients/android/AndroidManifest.xml")).unwrap();
    assert!(manifest.contains("net.example.demo"));
    assert!(manifest.contains("app.example.com"));
    assert!(manifest.contains("demo"));

    let java = fs::read_to_string(
        dir.path()
            .join("clients/android/src/net/example/demo/MainActivity.java"),
    )
    .unwrap();
    assert!(java.contains("https://app.example.com/"));
    // getUserMedia's resources are mapped to Android permissions: handing
    // them to requestPermissions as-is showed no prompt and always denied.
    assert!(!java.contains("requestPermissions(request.getResources()"));
    assert!(java
        .contains("RESOURCE_VIDEO_CAPTURE.equals(resource)) return \"android.permission.CAMERA\""));
}

#[test]
fn create_client_android_fcm_writes_gradle() {
    let dir = tempfile::tempdir().unwrap();
    make_app_skeleton(dir.path());

    let opts = ClientOptions {
        platform: "android".into(),
        url: "https://app.example.com/".into(),
        package_id: "net.example.demo".into(),
        scheme: "demo".into(),
        app_name: "Demo".into(),
        team_id: "TEAM".into(),
        fcm: true,
        folder: dir.path().to_str().unwrap().into(),
    };
    create_client(&opts).expect("generate android-fcm");

    assert!(dir
        .path()
        .join("clients/android-fcm/app/build.gradle")
        .exists());
    let svc = fs::read_to_string(dir.path().join(
        "clients/android-fcm/app/src/main/java/net/example/demo/SoliFirebaseMessagingService.java",
    ))
    .unwrap();
    assert!(svc.contains("FirebaseMessagingService"));
}

#[test]
fn create_client_ios_writes_swift() {
    let dir = tempfile::tempdir().unwrap();
    make_app_skeleton(dir.path());

    let opts = ClientOptions {
        platform: "ios".into(),
        url: "https://app.example.com/".into(),
        package_id: "net.example.demo".into(),
        scheme: "demo".into(),
        app_name: "Demo".into(),
        team_id: "ABCDE12345".into(),
        fcm: false,
        folder: dir.path().to_str().unwrap().into(),
    };
    create_client(&opts).expect("generate ios");

    let app_delegate =
        fs::read_to_string(dir.path().join("clients/ios/Demo/AppDelegate.swift")).unwrap();
    assert!(app_delegate.contains("didRegisterForRemoteNotifications"));
    assert!(app_delegate.contains("/devices"));
}

fn generate_shell(dir: &std::path::Path, platform: &str) {
    make_app_skeleton(dir);
    create_client(&ClientOptions {
        platform: platform.into(),
        url: "https://app.example.com/?a=1&b=2".into(),
        package_id: "net.example.demo".into(),
        scheme: "demo".into(),
        app_name: "Tom & \"Co\"".into(),
        team_id: "ABCDE12345".into(),
        fcm: false,
        folder: dir.to_str().unwrap().into(),
    })
    .expect("generate the shell");
}

/// The host half of the contract with `/__soli/native.js`.
fn assert_speaks_the_bridge(source: &str) {
    for part in [
        "soliNative",
        "data-soli-native",
        "data-soli-frameless",
        "\"args\"",
        "\"ok\"",
        "__soliNativeReply",
    ] {
        assert!(source.contains(part), "{part} is missing");
    }
    assert!(source.contains("SOLI_DESKTOP_NO_WINDOW"));
}

#[test]
fn create_client_macos_writes_an_appkit_shell() {
    let dir = tempfile::tempdir().unwrap();
    generate_shell(dir.path(), "macos");
    let root = dir.path().join("clients/macos");

    let plist = fs::read_to_string(root.join("Info.plist")).unwrap();
    assert!(
        plist.contains("<string>Tom &amp; \"Co\"</string>"),
        "{plist}"
    );
    assert!(plist.contains("?a=1&amp;b=2/</string>"), "{plist}");
    assert!(plist.contains("<string>net.example.demo</string>"));

    assert_speaks_the_bridge(&fs::read_to_string(root.join("main.swift")).unwrap());
    assert!(root.join("dmg-background.swift").exists());
    let ignored = fs::read_to_string(root.join(".gitignore")).unwrap();
    assert!(ignored.contains("/server.env"));
    for file in ["main.swift", "build.sh", "README.txt", "Info.plist"] {
        let text = fs::read_to_string(root.join(file)).unwrap();
        assert!(!text.contains("{{"), "{file} has a placeholder left");
    }
}

#[test]
fn create_client_linux_writes_a_webkitgtk_shell() {
    let dir = tempfile::tempdir().unwrap();
    generate_shell(dir.path(), "linux");
    let root = dir.path().join("clients/linux");

    let main = fs::read_to_string(root.join("src/main.rs")).unwrap();
    assert!(
        main.contains(r#"APP_NAME: &str = "Tom & \"Co\"";"#),
        "{main}"
    );
    assert_speaks_the_bridge(&main);
    assert!(root.join("net.example.demo.desktop").exists());
    for script in ["build.sh", "install.sh"] {
        let text = fs::read_to_string(root.join(script)).unwrap();
        assert!(!text.contains("{{"), "{script} has a placeholder left");
    }
}

/// Compiles the generated app where the compiler is: a Mac with the Xcode
/// command line tools.
#[cfg(target_os = "macos")]
#[test]
fn the_macos_shell_compiles() {
    let dir = tempfile::tempdir().unwrap();
    generate_shell(dir.path(), "macos");
    let output = std::process::Command::new(dir.path().join("clients/macos/build.sh"))
        .output()
        .expect("run build.sh");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(dir.path().join("clients/macos/build").read_dir().is_ok());
}

#[test]
fn create_offline_writes_sync_and_outbox() {
    let dir = tempfile::tempdir().unwrap();
    make_app_skeleton(dir.path());

    create_offline(dir.path().to_str().unwrap()).expect("generate offline");

    assert!(dir.path().join("app/models/sync_event.sl").exists());
    assert!(dir
        .path()
        .join("app/controllers/sync_controller.sl")
        .exists());
    assert!(dir.path().join("public/js/soli_outbox.js").exists());

    let routes = fs::read_to_string(dir.path().join("config/routes.sl")).unwrap();
    assert!(routes.contains("sync#push"));
    assert!(routes.contains("sync#pull"));
    assert!(!routes.contains("skip_csrf("), "{routes}");
    let controller =
        fs::read_to_string(dir.path().join("app/controllers/sync_controller.sl")).unwrap();
    assert!(
        controller.contains("let user = req[\"current_user\"] rescue nil"),
        "{controller}"
    );
    assert!(
        !controller.contains("session_get(\"user_id\")"),
        "{controller}"
    );

    let migration_names: Vec<_> = fs::read_dir(dir.path().join("db/migrations"))
        .unwrap()
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    assert!(migration_names
        .iter()
        .any(|n| n.contains("create_sync_events")));

    let mig = fs::read_to_string(
        dir.path().join("db/migrations").join(
            migration_names
                .iter()
                .find(|n| n.contains("create_sync_events"))
                .unwrap(),
        ),
    )
    .unwrap();
    // The migration must tolerate a collection that already exists. It is
    // written with `begin`/`rescue`, which the formatter canonicalises to the
    // `try`/`catch` synonym on the way out — assert the guard, not the spelling.
    assert!(
        mig.contains("try") && mig.contains("catch"),
        "migration should guard each step with try/rescue, got:\n{}",
        mig
    );
}

#[test]
fn create_app_links_writes_well_known_controller() {
    let dir = tempfile::tempdir().unwrap();
    make_app_skeleton(dir.path());

    let opts = AppLinksOptions {
        android_package: "net.example.demo".into(),
        android_sha256: "AA:BB".into(),
        apple_app_id: "TEAM.net.example.demo".into(),
        paths: vec!["/pings/*".into()],
    };
    create_app_links(dir.path().to_str().unwrap(), &opts).expect("app_links");

    let body =
        fs::read_to_string(dir.path().join("app/controllers/well_known_controller.sl")).unwrap();
    assert!(body.contains("AppLinks.android"));
    assert!(body.contains("AppLinks.apple"));

    let routes = fs::read_to_string(dir.path().join("config/routes.sl")).unwrap();
    assert!(routes.contains("assetlinks.json"));
    assert!(routes.contains("apple-app-site-association"));
}
