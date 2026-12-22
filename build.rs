/// Product name shown in file properties, Task Manager and the UAC prompt.
const PRODUCT_NAME: &str = "HWFetch";
const FILE_DESCRIPTION: &str = "HWFetch hardware information and live sensors";

const MANIFEST: &str = r#"
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0" xmlns:asmv3="urn:schemas-microsoft-com:asm.v3">
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="asInvoker" uiAccess="false" />
      </requestedPrivileges>
    </security>
  </trustInfo>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}" />
    </application>
  </compatibility>
  <asmv3:application>
    <asmv3:windowsSettings>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2,PerMonitor</dpiAwareness>
    </asmv3:windowsSettings>
  </asmv3:application>
</assembly>
"#;

fn should_skip_win_resources() -> bool {
    std::env::var("HWFETCH_SKIP_WIN_RESOURCES")
        .map(|v| {
            let v = v.trim();
            !v.is_empty() && v != "0" && !v.eq_ignore_ascii_case("false")
        })
        .unwrap_or(false)
}

fn embed_windows_resources() -> std::io::Result<()> {
    let mut res = winresource::WindowsResource::new();
    res.set_icon("icons/app.ico");
    res.set("ProductName", PRODUCT_NAME);
    res.set("FileDescription", FILE_DESCRIPTION);
    res.set_manifest(MANIFEST);
    res.compile()
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-changed=icons/app.ico");
    println!("cargo:rerun-if-env-changed=HWFETCH_SKIP_WIN_RESOURCES");
    slint_build::compile("ui/main.slint")?;
    let targets_windows = std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "windows");
    if targets_windows && !should_skip_win_resources() {
        embed_windows_resources()?;
    }
    Ok(())
}
