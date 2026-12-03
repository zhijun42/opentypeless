import AppKit
import Darwin

func fail(_ message: String) -> Never {
    FileHandle.standardError.write(Data((message + "\n").utf8))
    exit(EXIT_FAILURE)
}

guard
    let secret = ProcessInfo.processInfo.environment["DASHSCOPE_API_KEY"],
    !secret.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
else {
    fail("Export DASHSCOPE_API_KEY in this shell before launching OpenTypeless.")
}

let appPath = CommandLine.arguments.dropFirst().first
    ?? "/Applications/OpenTypeless.app"
let appURL = URL(fileURLWithPath: appPath, isDirectory: true)
guard Bundle(url: appURL)?.bundleIdentifier == "com.opentypeless.app" else {
    fail("The selected path is not an OpenTypeless app bundle.")
}

guard NSRunningApplication.runningApplications(withBundleIdentifier: "com.opentypeless.app").isEmpty
else {
    fail("Quit the running OpenTypeless instance before launching with the environment key.")
}

let configuration = NSWorkspace.OpenConfiguration()
configuration.environment = ["DASHSCOPE_API_KEY": secret]
configuration.arguments = ["--skip-cloud-session-restore"]
NSWorkspace.shared.openApplication(at: appURL, configuration: configuration) { _, error in
    if error != nil {
        fail("macOS could not launch OpenTypeless.")
    }
    exit(EXIT_SUCCESS)
}
RunLoop.main.run()
