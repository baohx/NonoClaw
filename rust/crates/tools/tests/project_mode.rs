//! Run separately from unit tests because the global VM defaults are set once.
use nonoclaw_tools::vm::{
    backend::configure_vm,
    project::{create_project, project_mode, validate_project_dir, ProjectMode},
    vm_root, VmSettings,
};
use std::fs;

#[test]
fn project_policies_survive_switches_without_changing_legacy_defaults() -> anyhow::Result<()> {
    let tmp = tempfile::tempdir()?;
    let home = tmp.path().canonicalize()?;
    let data = home.join("data");
    std::env::set_var("NONOCLAW_HOME", &data);
    configure_vm(VmSettings {
        default_execution: Some("host".into()),
        ..Default::default()
    });
    let legacy = home.join("legacy");
    fs::create_dir(&legacy)?;
    let create = |mode, name: &str| {
        let path = home.join(name);
        create_project(mode, "", path.to_str().unwrap(), "", "")
    };
    let hybrid = create(ProjectMode::Hybrid, "mixed")?;
    let local = create(ProjectMode::Local, "local")?;
    let empty = home.join("empty");
    fs::create_dir(&empty)?;
    let empty_project = create_project(ProjectMode::Local, "", empty.to_str().unwrap(), "", "")?;
    assert_eq!(empty_project, empty.canonicalize()?);
    let occupied = home.join("occupied");
    fs::create_dir(&occupied)?;
    fs::write(occupied.join("keep.txt"), "existing")?;
    assert!(create_project(ProjectMode::Local, "", occupied.to_str().unwrap(), "", "").is_err());
    let native = create_project(ProjectMode::default(), "app", "", "", "")?;
    assert_eq!(project_mode(&native), ProjectMode::Native);
    assert_eq!(project_mode(&hybrid), ProjectMode::Hybrid);
    assert_eq!(project_mode(&local), ProjectMode::Local);
    assert_eq!(project_mode(&legacy), ProjectMode::Local);
    assert!(create(ProjectMode::Local, "mixed").is_err());
    assert_eq!(project_mode(&hybrid), ProjectMode::Hybrid);
    assert!(create_project(ProjectMode::Native, "app", "", "", "").is_err());
    assert!(native.read_dir()?.next().is_none());
    validate_project_dir(&native)?;
    let private = vm_root(&native);
    assert_eq!(private, data.join("native-vms/app"));
    assert!(validate_project_dir(&private).is_err());
    fs::remove_file(private.join("workspace.json"))?;
    assert!(validate_project_dir(&native).is_err());
    assert_eq!(project_mode(&native), ProjectMode::Native);
    Ok(())
}
