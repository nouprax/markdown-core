//! Replay one edit: `replay BEFORE FROM TO INSERT` (escapes \n \r \t).
use markdown_core::session::{Edit, Profile, Session};
fn un(s: &str) -> String {
    s.replace("\\n", "\n")
        .replace("\\r", "\r")
        .replace("\\t", "\t")
}
fn main() {
    let args: Vec<String> = std::env::args().collect();
    let before = un(&args[1]);
    let edits: Vec<Edit> = args[2..]
        .chunks(3)
        .map(|c| {
            Edit::new(
                c[0].parse().unwrap()..c[1].parse().unwrap(),
                un(c.get(2).map_or("", String::as_str)),
            )
        })
        .collect();
    let profile = Profile::dialect();
    let mut session = Session::open(&before, &profile);
    let old = session.snapshot();
    println!("old segments {:?}", old.pieces());
    let applied = session.edit(old.revision(), &edits).unwrap();
    let text = applied.snapshot.text();
    println!("new segments {:?}", applied.snapshot.pieces());
    let fresh = Session::open(&text, &profile).snapshot();
    println!("fresh       {:?}", fresh.pieces());
    println!("{:?}", applied.delta);
    println!("{:?}", applied.work);
    println!("same: {:?}", applied.snapshot.same_structure(&fresh));
    let a = markdown_core::dump::dump(&applied.snapshot.document(), &text);
    let b = markdown_core::dump::dump(&fresh.document(), &text);
    if a != b {
        println!("--- incremental\n{a}--- fresh\n{b}");
    }
}
