Source: https://github.com/storytold/winit.git at 2732964c88457e3e4b796ac6b15ef7fb332a6aad (Apache-2.0).
An unmodified copy of the files the crate builds from. The fork backports
positioned Wayland file drops to the winit 0.30 API that eframe uses.
`Cargo.toml` patches crates.io with this directory. Return to the registry
crate once winit 0.30 or eframe's winit release carries the change.