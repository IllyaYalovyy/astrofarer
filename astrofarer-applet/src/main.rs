mod file_manager;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let _conn_res = zbus::block_on(
        zbus::connection::Builder::session()
            .name("org.freedesktop.FileManager1")
            .serve_at("/org/freedesktop/FileManager1", file_manager::FileManager)
            .build(),
    );

    astrofarer::desktop()
}
