//! Agent adapters: hooks install/remove, signal, and doctor (Lane D).

pub fn doctor_stub() {
    println!("aoc doctor: not implemented yet (M1)");
}

pub fn hooks_install_stub() {
    println!("aoc hooks install: not implemented yet (M1)");
}

pub fn hooks_remove_stub() {
    println!("aoc hooks remove: not implemented yet (M1)");
}

pub fn signal_stub(needs: Option<&str>, clear: bool, message: Option<&str>) {
    println!(
        "aoc signal: not implemented yet (M1) [needs={needs:?}, clear={clear}, message={message:?}]"
    );
}
