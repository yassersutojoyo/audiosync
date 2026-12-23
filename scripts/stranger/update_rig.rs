
/// The elevated copy's work on a real install, for a runner only: the package
/// carries a throwaway signature, so `run_args` runs here instead of the exe.
#[cfg(all(test, windows))]
mod rig {
    use std::ffi::OsString;

    use super::*;

    #[test]
    #[ignore = "changes a real install"]
    fn updates_a_real_install() {
        let var = |name: &str| std::env::var_os(name).unwrap_or_else(|| panic!("no {name}"));
        let bytes = std::fs::read(var("RIG_ZIP")).unwrap();
        let key = signature::test_key::new();
        let args: [OsString; 4] = [
            elevated::MARKER.into(),
            var("RIG_ZIP"),
            var("RIG_VERSION"),
            signature::test_key::sign(&key, &bytes).into(),
        ];
        let code = elevated::run_args(
            &args,
            &PathBuf::from(var("RIG_DIR")),
            &key.verifying_key(),
            &Version::parse("0.0.1").unwrap(),
            Arch::X64,
            &files::RealFiles,
            &DebugLog::new(Some(PathBuf::from(var("RIG_LOG")))),
        );
        let installed = elevated::outcome_of(code.unwrap(), archive::EXE_NAME);
        println!("the elevated copy: {installed:?}");
        assert!(matches!(installed, Installed::Done(_)));
    }
}
