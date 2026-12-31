import AuthenticationServices
import Foundation
import LocalAuthentication
import Security
import UIKit
import UniformTypeIdentifiers
import UserNotifications

/// Bridges the UIKit APIs the Rust platform layer cannot reach on its own.
///
/// `crates/client/flequit-platform/src/platform/ios.rs` declares each `@_cdecl`
/// function below as an `extern "C"` import. Keeping the Objective-C surface on
/// this side means Xcode type-checks it, and it is the only place that can
/// reach the key window — which a library cannot.
///
/// Every entry point is safe to call from a background thread: work that UIKit
/// requires on the main thread is dispatched there explicitly.

// MARK: - Status codes shared with Rust

private let bridgeOK: Int32 = 0
private let bridgeFailed: Int32 = 1

private let permissionGranted: Int32 = 0
private let permissionDenied: Int32 = 1
private let permissionNotDetermined: Int32 = 2

/// Matches `LifecycleEvent::from_code`.
private let lifecycleSuspend: Int32 = 0
private let lifecycleResume: Int32 = 1
private let lifecycleLowMemory: Int32 = 2

/// Implemented in Rust; see `flequit_ios_lifecycle_event`.
@_silgen_name("flequit_ios_lifecycle_event")
func flequit_ios_lifecycle_event(_ event: Int32)

/// Implemented in Rust; runs the Slint event loop and does not return.
@_silgen_name("flequit_ios_main")
func flequit_ios_main() -> Int32

// MARK: - Helpers

private func string(from pointer: UnsafePointer<CChar>?) -> String? {
    guard let pointer else { return nil }
    return String(cString: pointer)
}

/// Runs `body` on the main thread and waits for it.
///
/// UIKit presentation and `UIApplication.open` must happen on the main thread,
/// but Rust calls in from a Tokio worker. Callers must never invoke these
/// entry points *from* the main thread, or this would deadlock.
private func onMainSync<T>(_ body: @escaping () -> T) -> T {
    if Thread.isMainThread {
        return body()
    }
    var result: T!
    let semaphore = DispatchSemaphore(value: 0)
    DispatchQueue.main.async {
        result = body()
        semaphore.signal()
    }
    semaphore.wait()
    return result
}

private func topViewController() -> UIViewController? {
    let scene = UIApplication.shared.connectedScenes
        .compactMap { $0 as? UIWindowScene }
        .first { $0.activationState == .foregroundActive }
    var controller = scene?.windows.first(where: \.isKeyWindow)?.rootViewController
    while let presented = controller?.presentedViewController {
        controller = presented
    }
    return controller
}

// MARK: - Device

@_cdecl("flequit_ios_form_factor")
public func flequitIosFormFactor() -> Int32 {
    Int32(UIDevice.current.userInterfaceIdiom.rawValue)
}

/// iOS 16 and later answer with the model ("iPhone") instead of the user's name
/// for the device.
@_cdecl("flequit_ios_device_name")
public func flequitIosDeviceName(
    _ outBytes: UnsafeMutablePointer<UnsafeMutablePointer<UInt8>?>?,
    _ outLength: UnsafeMutablePointer<Int>?
) -> Int32 {
    let name = onMainSync { UIDevice.current.name }
    return handOut(Data(name.utf8), outBytes, outLength)
}

// MARK: - Notifications

@_cdecl("flequit_ios_notification_permission")
public func flequitIosNotificationPermission() -> Int32 {
    let semaphore = DispatchSemaphore(value: 0)
    var result = permissionNotDetermined

    UNUserNotificationCenter.current().getNotificationSettings { settings in
        switch settings.authorizationStatus {
        case .authorized, .provisional, .ephemeral:
            result = permissionGranted
        case .denied:
            result = permissionDenied
        default:
            result = permissionNotDetermined
        }
        semaphore.signal()
    }

    semaphore.wait()
    return result
}

@_cdecl("flequit_ios_request_notification_permission")
public func flequitIosRequestNotificationPermission() -> Int32 {
    let semaphore = DispatchSemaphore(value: 0)
    var result = permissionNotDetermined

    UNUserNotificationCenter.current().requestAuthorization(options: [.alert, .sound, .badge]) {
        granted, error in
        if let error {
            NSLog("flequit: notification authorisation failed: \(error)")
        }
        result = granted ? permissionGranted : permissionDenied
        semaphore.signal()
    }

    semaphore.wait()
    return result
}

/// Schedules a local notification. A `delaySeconds` of zero delivers at once.
@_cdecl("flequit_ios_notify")
public func flequitIosNotify(
    _ title: UnsafePointer<CChar>?,
    _ body: UnsafePointer<CChar>?,
    _ identifier: UnsafePointer<CChar>?,
    _ delaySeconds: Double
) -> Int32 {
    guard let identifier = string(from: identifier) else { return bridgeFailed }

    let content = UNMutableNotificationContent()
    content.title = string(from: title) ?? ""
    content.body = string(from: body) ?? ""
    content.sound = .default

    // UNTimeIntervalNotificationTrigger rejects intervals below one second, so
    // an immediate notification uses no trigger at all.
    let trigger: UNNotificationTrigger? =
        delaySeconds >= 1
        ? UNTimeIntervalNotificationTrigger(timeInterval: delaySeconds, repeats: false)
        : nil

    let request = UNNotificationRequest(
        identifier: identifier, content: content, trigger: trigger)

    // Reusing the identifier replaces the pending request, which is what makes
    // rescheduling a reminder idempotent.
    let semaphore = DispatchSemaphore(value: 0)
    var result = bridgeOK
    UNUserNotificationCenter.current().add(request) { error in
        if let error {
            NSLog("flequit: could not add notification: \(error)")
            result = bridgeFailed
        }
        semaphore.signal()
    }
    semaphore.wait()
    return result
}

@_cdecl("flequit_ios_cancel_notification")
public func flequitIosCancelNotification(_ identifier: UnsafePointer<CChar>?) -> Int32 {
    guard let identifier = string(from: identifier) else { return bridgeFailed }
    let center = UNUserNotificationCenter.current()
    center.removePendingNotificationRequests(withIdentifiers: [identifier])
    center.removeDeliveredNotifications(withIdentifiers: [identifier])
    return bridgeOK
}

/// Hands out the identifiers of the notifications still waiting to be shown,
/// one per line.
@_cdecl("flequit_ios_pending_notifications")
public func flequitIosPendingNotifications(
    _ outBytes: UnsafeMutablePointer<UnsafeMutablePointer<UInt8>?>?,
    _ outLength: UnsafeMutablePointer<Int>?
) -> Int32 {
    let semaphore = DispatchSemaphore(value: 0)
    var identifiers: [String] = []
    UNUserNotificationCenter.current().getPendingNotificationRequests { requests in
        identifiers = requests.map(\.identifier)
        semaphore.signal()
    }
    semaphore.wait()
    return handOut(Data(identifiers.joined(separator: "\n").utf8), outBytes, outLength)
}

// MARK: - URLs

@_cdecl("flequit_ios_open_url")
public func flequitIosOpenURL(_ url: UnsafePointer<CChar>?) -> Int32 {
    guard let text = string(from: url), let target = URL(string: text) else {
        return bridgeFailed
    }
    return onMainSync {
        guard UIApplication.shared.canOpenURL(target) else { return bridgeFailed }
        UIApplication.shared.open(target)
        return bridgeOK
    }
}

// MARK: - Login page

public typealias LoginCallback = @convention(c) (
    UnsafeMutableRawPointer?, UnsafePointer<CChar>?
) -> Void

/// The scheme of `LOGIN_REDIRECT` in `crates/client/flequit-platform/src/login.rs`. The
/// session catches it by itself, so Info.plist does not declare it and no other
/// app can take the answer.
private let loginScheme = "com.varubogu.flequit"

/// Shows a login page over the app and reports the address it leads to, or null
/// when the user closes it. Reports exactly once, unless `start` returns false.
/// Used only on the main thread.
private final class LoginSession: NSObject, ASWebAuthenticationPresentationContextProviding {
    /// Keeps the session alive while its page is open.
    private static var current: LoginSession?

    private let callback: LoginCallback
    private let context: UnsafeMutableRawPointer?
    private let anchor: ASPresentationAnchor
    private var session: ASWebAuthenticationSession?
    private var isDone = false

    init(
        callback: @escaping LoginCallback, context: UnsafeMutableRawPointer?,
        anchor: ASPresentationAnchor
    ) {
        self.callback = callback
        self.context = context
        self.anchor = anchor
    }

    func start(_ page: URL) -> Bool {
        if let earlier = LoginSession.current {
            earlier.session?.cancel()
            earlier.report(nil)
        }
        let session = ASWebAuthenticationSession(url: page, callbackURLScheme: loginScheme) {
            address, error in
            if let error, (error as? ASWebAuthenticationSessionError)?.code != .canceledLogin {
                NSLog("flequit: the login page failed: \(error)")
            }
            DispatchQueue.main.async { self.report(address) }
        }
        session.presentationContextProvider = self
        self.session = session
        LoginSession.current = self
        if session.start() { return true }
        // Rust takes `context` back, so a late completion must not report.
        isDone = true
        LoginSession.current = nil
        return false
    }

    func presentationAnchor(for session: ASWebAuthenticationSession) -> ASPresentationAnchor {
        anchor
    }

    private func report(_ address: URL?) {
        guard !isDone else { return }
        isDone = true
        if LoginSession.current === self { LoginSession.current = nil }
        session = nil
        guard let address else {
            callback(context, nil)
            return
        }
        address.absoluteString.withCString { callback(context, $0) }
    }
}

@_cdecl("flequit_ios_open_login")
public func flequitIosOpenLogin(
    _ page: UnsafePointer<CChar>?,
    _ callback: @escaping LoginCallback,
    _ context: UnsafeMutableRawPointer?
) -> Int32 {
    guard let text = string(from: page), let target = URL(string: text) else {
        return bridgeFailed
    }
    return onMainSync {
        guard let anchor = topViewController()?.view.window else {
            NSLog("flequit: no window to show the login page over")
            return bridgeFailed
        }
        let login = LoginSession(callback: callback, context: context, anchor: anchor)
        return login.start(target) ? bridgeOK : bridgeFailed
    }
}

// MARK: - Owner check

public typealias VerificationCallback = @convention(c) (UnsafeMutableRawPointer?, Int32) -> Void

/// Match `user_verification::from_bridge_code` on the Rust side.
private let userVerified: Int32 = 0
private let userRefused: Int32 = 1
private let userCheckNotSetUp: Int32 = 2
private let userCheckFailed: Int32 = 3

/// Runs `body` on the main thread once the app is in front. The system turns
/// down a dialog that an app asks for while it is still coming back.
private func whenActive(_ body: @escaping () -> Void) {
    DispatchQueue.main.async {
        if UIApplication.shared.applicationState == .active {
            body()
            return
        }
        var observer: NSObjectProtocol?
        observer = NotificationCenter.default.addObserver(
            forName: UIApplication.didBecomeActiveNotification, object: nil, queue: .main
        ) { _ in
            if let observer { NotificationCenter.default.removeObserver(observer) }
            observer = nil
            body()
        }
    }
}

private func verificationResult(_ error: Error?) -> Int32 {
    switch (error as? LAError)?.code {
    case .passcodeNotSet:
        return userCheckNotSetUp
    case .authenticationFailed, .userCancel, .userFallback, .systemCancel, .appCancel:
        return userRefused
    default:
        NSLog("flequit: the owner check failed: \(String(describing: error))")
        return userCheckFailed
    }
}

/// Whether the device has a passcode, with or without Face ID or Touch ID.
@_cdecl("flequit_ios_can_verify_user")
public func flequitIosCanVerifyUser() -> Int32 {
    LAContext().canEvaluatePolicy(.deviceOwnerAuthentication, error: nil)
        ? bridgeOK : bridgeFailed
}

/// Asks for Face ID, Touch ID or the passcode. Reports exactly once.
@_cdecl("flequit_ios_verify_user")
public func flequitIosVerifyUser(
    _ reason: UnsafePointer<CChar>?,
    _ callback: @escaping VerificationCallback,
    _ context: UnsafeMutableRawPointer?
) {
    let reason = string(from: reason) ?? "Flequit"
    whenActive {
        let authentication = LAContext()
        authentication.evaluatePolicy(.deviceOwnerAuthentication, localizedReason: reason) {
            isVerified, error in
            // Keeps the context, and with it the dialog, until it is answered.
            withExtendedLifetime(authentication) {
                callback(context, isVerified ? userVerified : verificationResult(error))
            }
        }
    }
}

// MARK: - Document picker

public typealias DocumentCallback = @convention(c) (
    UnsafeMutableRawPointer?, UnsafePointer<CChar>?, UnsafePointer<CChar>?
) -> Void

/// Presents a document picker and reports the result exactly once.
///
/// Held by the presenting controller through its delegate, and released when
/// the callback has fired — the picker guarantees exactly one of
/// `didPickDocumentsAt` / `wasCancelled`.
private final class DocumentPickerDelegate: NSObject, UIDocumentPickerDelegate {
    private let callback: DocumentCallback
    private let context: UnsafeMutableRawPointer?
    /// Makes the reference Rust remembers the selection by.
    private let makeReference: (URL) -> String?
    private var reported = false
    /// Keeps `self` alive while UIKit holds only a weak delegate reference.
    private var retained: DocumentPickerDelegate?

    init(
        callback: @escaping DocumentCallback, context: UnsafeMutableRawPointer?,
        makeReference: @escaping (URL) -> String?
    ) {
        self.callback = callback
        self.context = context
        self.makeReference = makeReference
        super.init()
        self.retained = self
    }

    func documentPicker(
        _ controller: UIDocumentPickerViewController, didPickDocumentsAt urls: [URL]
    ) {
        guard let url = urls.first else {
            report(reference: nil, displayName: nil)
            return
        }
        let reference = makeReference(url)
        report(reference: reference, displayName: url.lastPathComponent)
    }

    func documentPickerWasCancelled(_ controller: UIDocumentPickerViewController) {
        report(reference: nil, displayName: nil)
    }

    private func report(reference: String?, displayName: String?) {
        guard !reported else { return }
        reported = true
        withOptionalCString(reference) { referencePointer in
            withOptionalCString(displayName) { namePointer in
                callback(context, referencePointer, namePointer)
            }
        }
        retained = nil
    }

    private func withOptionalCString(
        _ value: String?, _ body: (UnsafePointer<CChar>?) -> Void
    ) {
        guard let value else {
            body(nil)
            return
        }
        value.withCString { body($0) }
    }
}

private func documentReference(_ url: URL) -> String? {
    // A security-scoped bookmark is what survives a restart; the plain URL
    // stops being readable as soon as the picker's grant lapses.
    if let bookmark = try? url.bookmarkData(
        options: .minimalBookmark, includingResourceValuesForKeys: nil, relativeTo: nil)
    {
        return bookmark.base64EncodedString()
    }
    NSLog("flequit: could not bookmark the selected document; using the raw url")
    return url.absoluteString
}

private func presentPicker(
    _ makeController: @escaping () -> UIDocumentPickerViewController,
    _ callback: @escaping DocumentCallback,
    _ context: UnsafeMutableRawPointer?,
    makeReference: @escaping (URL) -> String? = documentReference
) -> Int32 {
    onMainSync {
        guard let presenter = topViewController() else {
            NSLog("flequit: no view controller to present the document picker from")
            return bridgeFailed
        }
        let controller = makeController()
        let delegate = DocumentPickerDelegate(
            callback: callback, context: context, makeReference: makeReference)
        controller.delegate = delegate
        presenter.present(controller, animated: true)
        return bridgeOK
    }
}

@_cdecl("flequit_ios_pick_document")
public func flequitIosPickDocument(
    _ contentType: UnsafePointer<CChar>?,
    _ callback: @escaping DocumentCallback,
    _ context: UnsafeMutableRawPointer?
) -> Int32 {
    let identifier = string(from: contentType) ?? "public.data"
    return presentPicker(
        {
            UIDocumentPickerViewController(
                forOpeningContentTypes: [UTType(identifier) ?? .data], asCopy: false)
        }, callback, context)
}

@_cdecl("flequit_ios_create_document")
public func flequitIosCreateDocument(
    _ suggestedName: UnsafePointer<CChar>?,
    _ callback: @escaping DocumentCallback,
    _ context: UnsafeMutableRawPointer?
) -> Int32 {
    let name = string(from: suggestedName) ?? "flequit.json"
    // The picker can only export a file that already exists, so an empty one is
    // staged in tmp/ and the user chooses where it lands.
    let staged = FileManager.default.temporaryDirectory.appendingPathComponent(name)
    if !FileManager.default.fileExists(atPath: staged.path) {
        FileManager.default.createFile(atPath: staged.path, contents: Data())
    }
    return presentPicker(
        { UIDocumentPickerViewController(forExporting: [staged], asCopy: false) },
        callback, context)
}

// MARK: - Document access

/// Resolves a reference produced by the picker back into a usable URL.
private func resolve(reference: String) -> (url: URL, scoped: Bool)? {
    if let data = Data(base64Encoded: reference) {
        var stale = false
        if let url = try? URL(
            resolvingBookmarkData: data, options: [], relativeTo: nil,
            bookmarkDataIsStale: &stale)
        {
            return (url, true)
        }
    }
    guard let url = URL(string: reference) else { return nil }
    return (url, false)
}

@_cdecl("flequit_ios_read_document")
public func flequitIosReadDocument(
    _ reference: UnsafePointer<CChar>?,
    _ outBytes: UnsafeMutablePointer<UnsafeMutablePointer<UInt8>?>?,
    _ outLength: UnsafeMutablePointer<Int>?
) -> Int32 {
    guard let text = string(from: reference), let resolved = resolve(reference: text),
        let outBytes, let outLength
    else { return bridgeFailed }

    if resolved.scoped {
        guard resolved.url.startAccessingSecurityScopedResource() else { return bridgeFailed }
    }
    defer {
        if resolved.scoped { resolved.url.stopAccessingSecurityScopedResource() }
    }

    guard let data = try? Data(contentsOf: resolved.url) else { return bridgeFailed }

    // Rust copies out of this buffer and then calls `flequit_ios_free`.
    let buffer = UnsafeMutablePointer<UInt8>.allocate(capacity: max(data.count, 1))
    data.copyBytes(to: buffer, count: data.count)
    outBytes.pointee = buffer
    outLength.pointee = data.count
    return bridgeOK
}

@_cdecl("flequit_ios_write_document")
public func flequitIosWriteDocument(
    _ reference: UnsafePointer<CChar>?,
    _ bytes: UnsafePointer<UInt8>?,
    _ length: Int
) -> Int32 {
    guard let text = string(from: reference), let resolved = resolve(reference: text), let bytes
    else { return bridgeFailed }

    if resolved.scoped {
        guard resolved.url.startAccessingSecurityScopedResource() else { return bridgeFailed }
    }
    defer {
        if resolved.scoped { resolved.url.stopAccessingSecurityScopedResource() }
    }

    let data = Data(bytes: bytes, count: length)
    do {
        try data.write(to: resolved.url, options: .atomic)
        return bridgeOK
    } catch {
        NSLog("flequit: could not write the selected document: \(error)")
        return bridgeFailed
    }
}

@_cdecl("flequit_ios_free")
public func flequitIosFree(_ bytes: UnsafeMutablePointer<UInt8>?, _ length: Int) {
    bytes?.deallocate()
}

// MARK: - Picked folders
//
// Rust remembers a folder by a short id; the security-scoped bookmark behind it
// lives in the user defaults, because iOS asks for a new one now and then.
// Paths are relative to the picked folder and separated by "/".

private let folderPrefix = "folder:"
private let folderNotFound: Int32 = 2
/// How long the app behind a folder may take before an access is given up. A
/// file that is still only in the cloud is downloaded within this time.
private let coordinationTimeout: TimeInterval = 30

private func bookmarkKey(_ reference: String) -> String { "flequit.bookmark.\(reference)" }

private func saveBookmark(_ url: URL, as reference: String) -> Bool {
    do {
        let bookmark = try url.bookmarkData(
            options: .minimalBookmark, includingResourceValuesForKeys: nil, relativeTo: nil)
        UserDefaults.standard.set(bookmark, forKey: bookmarkKey(reference))
        return true
    } catch {
        NSLog("flequit: could not bookmark the selected folder: \(error)")
        return false
    }
}

private func folderReference(_ url: URL) -> String? {
    let isScoped = url.startAccessingSecurityScopedResource()
    defer { if isScoped { url.stopAccessingSecurityScopedResource() } }
    let reference = folderPrefix + UUID().uuidString
    return saveBookmark(url, as: reference) ? reference : nil
}

/// Runs `body` with access to the folder. Fails when the user took the access
/// away or the folder is gone.
private func withFolder(
    _ pointer: UnsafePointer<CChar>?, _ body: (URL) throws -> Int32
) -> Int32 {
    guard let reference = string(from: pointer),
        let bookmark = UserDefaults.standard.data(forKey: bookmarkKey(reference))
    else {
        NSLog("flequit: unknown folder")
        return bridgeFailed
    }
    do {
        var isStale = false
        let url = try URL(
            resolvingBookmarkData: bookmark, options: [], relativeTo: nil,
            bookmarkDataIsStale: &isStale)
        guard url.startAccessingSecurityScopedResource() else {
            NSLog("flequit: no access to the folder any more")
            return bridgeFailed
        }
        defer { url.stopAccessingSecurityScopedResource() }
        if isStale { _ = saveBookmark(url, as: reference) }
        return try body(url)
    } catch {
        NSLog("flequit: folder access failed: \(error)")
        return bridgeFailed
    }
}

/// Runs `body` while a coordinator holds the file, and gives up after
/// `coordinationTimeout`.
private func coordinated<T>(
    _ start: (NSFileCoordinator, NSErrorPointer, @escaping (URL) -> Void) -> Void,
    _ body: @escaping (URL) throws -> T
) throws -> T {
    let coordinator = NSFileCoordinator()
    let timeout = DispatchWorkItem { coordinator.cancel() }
    DispatchQueue.global().asyncAfter(deadline: .now() + coordinationTimeout, execute: timeout)
    defer { timeout.cancel() }

    var coordinationError: NSError?
    var result: Result<T, Error>?
    start(coordinator, &coordinationError) { url in
        result = Result { try body(url) }
    }
    if let coordinationError { throw coordinationError }
    guard let result else { throw CocoaError(.userCancelled) }
    return try result.get()
}

private func coordinatedRead<T>(_ url: URL, _ body: @escaping (URL) throws -> T) throws -> T {
    try coordinated(
        { coordinator, error, accessor in
            coordinator.coordinate(
                readingItemAt: url, options: [], error: error, byAccessor: accessor)
        }, body)
}

private func coordinatedWrite(
    _ url: URL, _ options: NSFileCoordinator.WritingOptions, _ body: @escaping (URL) throws -> Void
) throws {
    try coordinated(
        { coordinator, error, accessor in
            coordinator.coordinate(
                writingItemAt: url, options: options, error: error, byAccessor: accessor)
        }, body)
}

private func isMissing(_ error: Error) -> Bool {
    let code = (error as? CocoaError)?.code
    return code == .fileReadNoSuchFile || code == .fileNoSuchFile
}

/// Hands `data` to Rust, which copies it and then calls `flequit_ios_free`.
private func handOut(
    _ data: Data,
    _ outBytes: UnsafeMutablePointer<UnsafeMutablePointer<UInt8>?>?,
    _ outLength: UnsafeMutablePointer<Int>?
) -> Int32 {
    guard let outBytes, let outLength else { return bridgeFailed }
    let buffer = UnsafeMutablePointer<UInt8>.allocate(capacity: max(data.count, 1))
    data.copyBytes(to: buffer, count: data.count)
    outBytes.pointee = buffer
    outLength.pointee = data.count
    return bridgeOK
}

private let listedKeys: [URLResourceKey] = [
    .isDirectoryKey, .fileSizeKey, .contentModificationDateKey,
]

private func contents(of directory: URL) throws -> [URL] {
    try coordinatedRead(directory) { url in
        try FileManager.default.contentsOfDirectory(
            at: url, includingPropertiesForKeys: listedKeys)
    }
}

private func appendListing(of directory: URL, path: String, to listing: inout String) throws {
    for item in try contents(of: directory) {
        var name = item.lastPathComponent
        // iCloud Drive shows a file it has not downloaded as ".name.icloud".
        let isPlaceholder = name.hasPrefix(".") && name.hasSuffix(".icloud")
        if isPlaceholder {
            name = String(name.dropFirst().dropLast(".icloud".count))
        }
        if name.contains("\n") { continue }
        let itemPath = path + "/" + name
        let values = try? item.resourceValues(forKeys: Set(listedKeys))
        if values?.isDirectory == true {
            try appendListing(of: item, path: itemPath, to: &listing)
            continue
        }
        // -1 stands for unknown. A placeholder has its own size, not the file's.
        let size = isPlaceholder ? -1 : values?.fileSize ?? -1
        var modified: Int64 = -1
        if !isPlaceholder, let date = values?.contentModificationDate {
            modified = Int64(date.timeIntervalSince1970 * 1000)
        }
        listing += "\(size)\t\(modified)\t\(itemPath)\n"
    }
}

/// `startAt` is unused; it keeps the signature of the other pickers.
@_cdecl("flequit_ios_pick_folder")
public func flequitIosPickFolder(
    _ startAt: UnsafePointer<CChar>?,
    _ callback: @escaping DocumentCallback,
    _ context: UnsafeMutableRawPointer?
) -> Int32 {
    presentPicker(
        { UIDocumentPickerViewController(forOpeningContentTypes: [.folder], asCopy: false) },
        callback, context, makeReference: folderReference)
}

@_cdecl("flequit_ios_folder_name")
public func flequitIosFolderName(
    _ folder: UnsafePointer<CChar>?,
    _ outBytes: UnsafeMutablePointer<UnsafeMutablePointer<UInt8>?>?,
    _ outLength: UnsafeMutablePointer<Int>?
) -> Int32 {
    withFolder(folder) { url in
        handOut(Data(url.lastPathComponent.utf8), outBytes, outLength)
    }
}

/// One "size \t modified \t path" line for every file below `path`.
@_cdecl("flequit_ios_list_folder")
public func flequitIosListFolder(
    _ folder: UnsafePointer<CChar>?,
    _ path: UnsafePointer<CChar>?,
    _ outBytes: UnsafeMutablePointer<UnsafeMutablePointer<UInt8>?>?,
    _ outLength: UnsafeMutablePointer<Int>?
) -> Int32 {
    guard let path = string(from: path) else { return bridgeFailed }
    return withFolder(folder) { url in
        // The picked folder itself has to answer, or everything in it would
        // look deleted.
        var directory = url
        for part in path.split(separator: "/") {
            let next = try contents(of: directory).first { $0.lastPathComponent == part }
            guard let next else { return handOut(Data(), outBytes, outLength) }
            directory = next
        }
        var listing = ""
        try appendListing(of: directory, path: path, to: &listing)
        return handOut(Data(listing.utf8), outBytes, outLength)
    }
}

@_cdecl("flequit_ios_read_folder_file")
public func flequitIosReadFolderFile(
    _ folder: UnsafePointer<CChar>?,
    _ path: UnsafePointer<CChar>?,
    _ outBytes: UnsafeMutablePointer<UnsafeMutablePointer<UInt8>?>?,
    _ outLength: UnsafeMutablePointer<Int>?
) -> Int32 {
    guard let path = string(from: path) else { return bridgeFailed }
    return withFolder(folder) { url in
        do {
            let data = try coordinatedRead(url.appendingPathComponent(path)) {
                try Data(contentsOf: $0)
            }
            return handOut(data, outBytes, outLength)
        } catch where isMissing(error) {
            return folderNotFound
        }
    }
}

@_cdecl("flequit_ios_write_folder_file")
public func flequitIosWriteFolderFile(
    _ folder: UnsafePointer<CChar>?,
    _ path: UnsafePointer<CChar>?,
    _ bytes: UnsafePointer<UInt8>?,
    _ length: Int
) -> Int32 {
    guard let path = string(from: path), let bytes else { return bridgeFailed }
    let data = Data(bytes: bytes, count: length)
    return withFolder(folder) { url in
        let file = url.appendingPathComponent(path)
        try coordinatedWrite(file, .forReplacing) { target in
            try FileManager.default.createDirectory(
                at: target.deletingLastPathComponent(), withIntermediateDirectories: true)
            try data.write(to: target, options: .atomic)
        }
        return bridgeOK
    }
}

@_cdecl("flequit_ios_remove_folder_file")
public func flequitIosRemoveFolderFile(
    _ folder: UnsafePointer<CChar>?, _ path: UnsafePointer<CChar>?
) -> Int32 {
    guard let path = string(from: path) else { return bridgeFailed }
    return withFolder(folder) { url in
        do {
            try coordinatedWrite(url.appendingPathComponent(path), .forDeleting) {
                try FileManager.default.removeItem(at: $0)
            }
        } catch where isMissing(error) {
            // Removing a missing file succeeds.
        }
        return bridgeOK
    }
}

// MARK: - Lifecycle

/// Forwards UIKit's lifecycle notifications to Rust.
///
/// Registered once by the app delegate; the observers live for the whole
/// process, so there is nothing to tear down.
enum LifecycleForwarder {
    static func install() {
        let center = NotificationCenter.default
        center.addObserver(
            forName: UIApplication.didEnterBackgroundNotification, object: nil, queue: nil
        ) { _ in flequit_ios_lifecycle_event(lifecycleSuspend) }

        center.addObserver(
            forName: UIApplication.willEnterForegroundNotification, object: nil, queue: nil
        ) { _ in flequit_ios_lifecycle_event(lifecycleResume) }

        center.addObserver(
            forName: UIApplication.didReceiveMemoryWarningNotification, object: nil, queue: nil
        ) { _ in flequit_ios_lifecycle_event(lifecycleLowMemory) }
    }
}

// MARK: - Keychain (signing keys and other secrets)
//
// Generic-password items under one service, readable only on this device
// after its first unlock. Rust never writes secrets to a file.

private let keychainService = "com.varubogu.flequit"
private let keychainNotFound: Int32 = 2

private func keychainQuery(_ name: String) -> [String: Any] {
    [
        kSecClass as String: kSecClassGenericPassword,
        kSecAttrService as String: keychainService,
        kSecAttrAccount as String: name,
    ]
}

@_cdecl("flequit_ios_read_secret")
public func flequitIosReadSecret(
    _ name: UnsafePointer<CChar>?,
    _ outBytes: UnsafeMutablePointer<UnsafeMutablePointer<UInt8>?>?,
    _ outLength: UnsafeMutablePointer<Int>?
) -> Int32 {
    guard let text = string(from: name), let outBytes, let outLength else { return bridgeFailed }
    var query = keychainQuery(text)
    query[kSecReturnData as String] = true
    query[kSecMatchLimit as String] = kSecMatchLimitOne
    var item: CFTypeRef?
    let status = SecItemCopyMatching(query as CFDictionary, &item)
    if status == errSecItemNotFound { return keychainNotFound }
    guard status == errSecSuccess, let data = item as? Data else {
        NSLog("flequit: keychain read failed: \(status)")
        return bridgeFailed
    }
    // Rust copies out of this buffer and then calls `flequit_ios_free`.
    let buffer = UnsafeMutablePointer<UInt8>.allocate(capacity: max(data.count, 1))
    data.copyBytes(to: buffer, count: data.count)
    outBytes.pointee = buffer
    outLength.pointee = data.count
    return bridgeOK
}

@_cdecl("flequit_ios_write_secret")
public func flequitIosWriteSecret(
    _ name: UnsafePointer<CChar>?,
    _ bytes: UnsafePointer<UInt8>?,
    _ length: Int
) -> Int32 {
    guard let text = string(from: name), let bytes else { return bridgeFailed }
    let data = Data(bytes: bytes, count: length)
    SecItemDelete(keychainQuery(text) as CFDictionary)
    var item = keychainQuery(text)
    item[kSecValueData as String] = data
    item[kSecAttrAccessible as String] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
    let status = SecItemAdd(item as CFDictionary, nil)
    guard status == errSecSuccess else {
        NSLog("flequit: keychain write failed: \(status)")
        return bridgeFailed
    }
    return bridgeOK
}

@_cdecl("flequit_ios_delete_secret")
public func flequitIosDeleteSecret(_ name: UnsafePointer<CChar>?) -> Int32 {
    guard let text = string(from: name) else { return bridgeFailed }
    let status = SecItemDelete(keychainQuery(text) as CFDictionary)
    guard status == errSecSuccess || status == errSecItemNotFound else {
        NSLog("flequit: keychain delete failed: \(status)")
        return bridgeFailed
    }
    return bridgeOK
}
