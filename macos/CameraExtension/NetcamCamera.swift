// The netcam camera: one provider, one device ("netcam"), one video stream.
//
// While at least one app is using the camera, the extension runs the Rust
// receiver (libnetcam, see ../../include/netcam.h). It broadcasts a
// subscription on the local network, the netcam sender on the Pi answers with
// RTP/JPEG, and each decoded frame comes back here as UYVY ('2vuy') and is
// sent to the apps. With no stream the receiver delivers a "NO SIGNAL" card,
// so the camera never freezes. When the last app stops, the receiver stops,
// the subscription lapses, and the Pi turns its camera off.

import CoreMediaIO
import CoreVideo
import Foundation
import IOKit.audio
import os.log

let netcamWidth: Int32 = 1920
let netcamHeight: Int32 = 1080
let netcamFPS: Int32 = 30
private let log = Logger(subsystem: "netcam.camera", category: "camera")

// Fixed IDs so apps remember "netcam" as the chosen camera across restarts.
private let deviceUUID = UUID(uuidString: "6B1F3C52-6F0E-4C0B-9C36-2E8D6E1A7A01")!
private let streamUUID = UUID(uuidString: "6B1F3C52-6F0E-4C0B-9C36-2E8D6E1A7A02")!

// MARK: - Provider

final class NetcamProviderSource: NSObject, CMIOExtensionProviderSource {
    private(set) var provider: CMIOExtensionProvider!
    private var deviceSource: NetcamDeviceSource!

    init(clientQueue: DispatchQueue?) {
        super.init()
        provider = CMIOExtensionProvider(source: self, clientQueue: clientQueue)
        deviceSource = NetcamDeviceSource(localizedName: "netcam")
        do {
            try provider.addDevice(deviceSource.device)
        } catch {
            fatalError("netcam: addDevice failed: \(error)")
        }
    }

    func connect(to client: CMIOExtensionClient) throws {}
    func disconnect(from client: CMIOExtensionClient) {}

    var availableProperties: Set<CMIOExtensionProperty> { [.providerManufacturer] }

    func providerProperties(forProperties properties: Set<CMIOExtensionProperty>) throws
        -> CMIOExtensionProviderProperties
    {
        let props = CMIOExtensionProviderProperties(dictionary: [:])
        if properties.contains(.providerManufacturer) {
            props.manufacturer = "netcam"
        }
        return props
    }

    func setProviderProperties(_ providerProperties: CMIOExtensionProviderProperties) throws {}
}

// MARK: - Device

final class NetcamDeviceSource: NSObject, CMIOExtensionDeviceSource {
    private(set) var device: CMIOExtensionDevice!
    private var streamSource: NetcamStreamSource!
    private var formatDescription: CMFormatDescription!
    private var bufferPool: CVPixelBufferPool!
    private let bufferAuxAttributes: NSDictionary = [kCVPixelBufferPoolAllocationThresholdKey: 5]

    private let lock = NSLock()
    private var receiver: OpaquePointer?  // netcam_receiver *
    private var clients = 0

    init(localizedName: String) {
        super.init()
        device = CMIOExtensionDevice(
            localizedName: localizedName, deviceID: deviceUUID, legacyDeviceID: nil, source: self)

        CMVideoFormatDescriptionCreate(
            allocator: kCFAllocatorDefault, codecType: kCVPixelFormatType_422YpCbCr8,
            width: netcamWidth, height: netcamHeight, extensions: nil,
            formatDescriptionOut: &formatDescription)

        let attrs: [String: Any] = [
            kCVPixelBufferWidthKey as String: netcamWidth,
            kCVPixelBufferHeightKey as String: netcamHeight,
            kCVPixelBufferPixelFormatTypeKey as String: kCVPixelFormatType_422YpCbCr8,
            kCVPixelBufferIOSurfacePropertiesKey as String: [String: Any](),
        ]
        CVPixelBufferPoolCreate(kCFAllocatorDefault, nil, attrs as CFDictionary, &bufferPool)

        let frameDuration = CMTime(value: 1, timescale: netcamFPS)
        let format = CMIOExtensionStreamFormat(
            formatDescription: formatDescription, maxFrameDuration: frameDuration,
            minFrameDuration: frameDuration, validFrameDurations: nil)
        streamSource = NetcamStreamSource(
            localizedName: "netcam.video", streamID: streamUUID, streamFormat: format, device: device)
        do {
            try device.addStream(streamSource.stream)
        } catch {
            fatalError("netcam: addStream failed: \(error)")
        }
    }

    var availableProperties: Set<CMIOExtensionProperty> { [.deviceTransportType, .deviceModel] }

    func deviceProperties(forProperties properties: Set<CMIOExtensionProperty>) throws
        -> CMIOExtensionDeviceProperties
    {
        let props = CMIOExtensionDeviceProperties(dictionary: [:])
        if properties.contains(.deviceTransportType) {
            props.transportType = kIOAudioDeviceTransportTypeVirtual
        }
        if properties.contains(.deviceModel) {
            props.model = "netcam network camera"
        }
        return props
    }

    func setDeviceProperties(_ deviceProperties: CMIOExtensionDeviceProperties) throws {}

    // Called by the stream when an app starts / stops using the camera.
    func startStreaming() {
        lock.lock()
        defer { lock.unlock() }
        clients += 1
        guard receiver == nil else { return }
        let ctx = Unmanaged.passUnretained(self).toOpaque()
        // listen 0.0.0.0:5000, sender found by broadcast (from = nil)
        receiver = netcam_receiver_start(
            nil, nil, UInt32(netcamWidth), UInt32(netcamHeight), UInt32(netcamFPS),
            NETCAM_PIXEL_UYVY,
            { ctx, pixels, width, height, bytesPerRow in
                guard let ctx, let pixels else { return }
                Unmanaged<NetcamDeviceSource>.fromOpaque(ctx).takeUnretainedValue()
                    .deliver(pixels, Int(width), Int(height), Int(bytesPerRow))
            }, ctx)
        if receiver == nil {
            log.error("netcam: could not start receiver (UDP 5000 busy?)")
        } else {
            log.info("netcam: receiver started")
        }
    }

    func stopStreaming() {
        lock.lock()
        clients = max(0, clients - 1)
        let toStop = clients == 0 ? receiver : nil
        if clients == 0 { receiver = nil }
        lock.unlock()
        if let toStop {
            netcam_receiver_stop(toStop)  // joins the thread; no callbacks after this
            log.info("netcam: receiver stopped")
        }
    }

    /// Runs on the receiver thread for every frame (camera or "no signal").
    fileprivate func deliver(_ pixels: UnsafePointer<UInt8>, _ width: Int, _ height: Int, _ srcBytesPerRow: Int) {
        var pixelBuffer: CVPixelBuffer?
        let err = CVPixelBufferPoolCreatePixelBufferWithAuxAttributes(
            kCFAllocatorDefault, bufferPool, bufferAuxAttributes, &pixelBuffer)
        guard err == kCVReturnSuccess, let pixelBuffer else { return }

        CVPixelBufferLockBaseAddress(pixelBuffer, [])
        if let base = CVPixelBufferGetBaseAddress(pixelBuffer) {
            let dst = base.assumingMemoryBound(to: UInt8.self)
            let dstBytesPerRow = CVPixelBufferGetBytesPerRow(pixelBuffer)
            let rowBytes = min(width * 2, dstBytesPerRow, srcBytesPerRow)
            for row in 0..<min(height, CVPixelBufferGetHeight(pixelBuffer)) {
                memcpy(dst + row * dstBytesPerRow, pixels + row * srcBytesPerRow, rowBytes)
            }
        }
        CVPixelBufferUnlockBaseAddress(pixelBuffer, [])

        var timing = CMSampleTimingInfo()
        timing.presentationTimeStamp = CMClockGetTime(CMClockGetHostTimeClock())
        var sampleBuffer: CMSampleBuffer?
        let status = CMSampleBufferCreateForImageBuffer(
            allocator: kCFAllocatorDefault, imageBuffer: pixelBuffer, dataReady: true,
            makeDataReadyCallback: nil, refcon: nil, formatDescription: formatDescription,
            sampleTiming: &timing, sampleBufferOut: &sampleBuffer)
        guard status == noErr, let sampleBuffer else { return }
        streamSource.stream.send(
            sampleBuffer, discontinuity: [],
            hostTimeInNanoseconds: UInt64(timing.presentationTimeStamp.seconds * Double(NSEC_PER_SEC)))
    }
}

// MARK: - Stream

final class NetcamStreamSource: NSObject, CMIOExtensionStreamSource {
    private(set) var stream: CMIOExtensionStream!
    let device: CMIOExtensionDevice
    private let streamFormat: CMIOExtensionStreamFormat

    init(localizedName: String, streamID: UUID, streamFormat: CMIOExtensionStreamFormat, device: CMIOExtensionDevice) {
        self.device = device
        self.streamFormat = streamFormat
        super.init()
        stream = CMIOExtensionStream(
            localizedName: localizedName, streamID: streamID, direction: .source, clockType: .hostTime,
            source: self)
    }

    var formats: [CMIOExtensionStreamFormat] { [streamFormat] }

    var activeFormatIndex: Int = 0

    var availableProperties: Set<CMIOExtensionProperty> { [.streamActiveFormatIndex, .streamFrameDuration] }

    func streamProperties(forProperties properties: Set<CMIOExtensionProperty>) throws
        -> CMIOExtensionStreamProperties
    {
        let props = CMIOExtensionStreamProperties(dictionary: [:])
        if properties.contains(.streamActiveFormatIndex) {
            props.activeFormatIndex = 0
        }
        if properties.contains(.streamFrameDuration) {
            props.frameDuration = CMTime(value: 1, timescale: netcamFPS)
        }
        return props
    }

    func setStreamProperties(_ streamProperties: CMIOExtensionStreamProperties) throws {
        if let index = streamProperties.activeFormatIndex {
            activeFormatIndex = index
        }
    }

    func authorizedToStartStream(for client: CMIOExtensionClient) -> Bool { true }

    func startStream() throws {
        guard let deviceSource = device.source as? NetcamDeviceSource else {
            fatalError("netcam: unexpected device source")
        }
        deviceSource.startStreaming()
    }

    func stopStream() throws {
        guard let deviceSource = device.source as? NetcamDeviceSource else {
            fatalError("netcam: unexpected device source")
        }
        deviceSource.stopStreaming()
    }
}
