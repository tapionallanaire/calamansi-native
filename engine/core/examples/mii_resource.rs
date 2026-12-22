//! writes the built-in Mii resource file, to look at what titles are given
//! when the player has supplied none: mii_resource <CFL_Res.dat to write>

fn main() {
    let Some(path) = std::env::args_os().nth(1) else {
        eprintln!("usage: mii_resource <file to write>");
        std::process::exit(2);
    };
    let file = zakuro_core::services::mii_resource::file();
    if let Err(error) = std::fs::write(&path, &file) {
        eprintln!("could not write {}: {error}", std::path::Path::new(&path).display());
        std::process::exit(1);
    }
    println!("{} bytes", file.len());
}
