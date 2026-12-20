// Translate rustc's x64 dlltool imports to the LLVM librarian distributed with rustc.
use std::{env,process::Command,path::Path};
fn main() {
    let args=env::args().collect::<Vec<_>>();
    let value=|option:&str|args.windows(2).find(|pair|pair[0]==option).map(|p|&p[1]);
    let def=value("-d").expect("missing DEF");
    let out=value("-l").expect("missing import library");
    let dll=value("-D").expect("missing DLL name");
    let contents=std::fs::read_to_string(def).unwrap();
    std::fs::write(def,format!("LIBRARY {dll}\n{contents}")).unwrap();
    let lib=Path::new(&args[0]).parent().unwrap().join("../lib/rustlib/x86_64-pc-windows-gnu/bin/rust-lld.exe");
    let status=Command::new(lib).args(["-flavor","link","/lib","/machine:x64"])
        .arg(format!("/def:{def}")).arg(format!("/out:{out}")).status().unwrap();
    if !status.success() { panic!("could not create library {out:?} {args:?}") }
}
