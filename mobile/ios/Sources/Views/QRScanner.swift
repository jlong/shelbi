import AVFoundation
import SwiftUI
import UIKit

/// The camera, reading QR codes. Calls `found` once per code it reads.
struct QRScanner: UIViewRepresentable {
    var found: (String) -> Void

    func makeUIView(context: Context) -> PreviewView {
        let view = PreviewView()
        view.found = found
        view.start()
        return view
    }

    func updateUIView(_ view: PreviewView, context: Context) {
        view.found = found
    }

    static func dismantleUIView(_ view: PreviewView, coordinator: ()) {
        view.stop()
    }

    /// Whether this device has a camera to scan with (a Simulator has none).
    static var available: Bool { AVCaptureDevice.default(for: .video) != nil }

    final class PreviewView: UIView, @preconcurrency AVCaptureMetadataOutputObjectsDelegate {
        override class var layerClass: AnyClass { AVCaptureVideoPreviewLayer.self }
        var found: ((String) -> Void)?
        private let session = AVCaptureSession()
        private var last: String?

        func start() {
            guard let device = AVCaptureDevice.default(for: .video),
                  let input = try? AVCaptureDeviceInput(device: device),
                  session.canAddInput(input)
            else { return }
            session.addInput(input)
            let output = AVCaptureMetadataOutput()
            guard session.canAddOutput(output) else { return }
            session.addOutput(output)
            output.setMetadataObjectsDelegate(self, queue: .main)
            output.metadataObjectTypes = [.qr]
            let layer = self.layer as! AVCaptureVideoPreviewLayer
            layer.session = session
            layer.videoGravity = .resizeAspectFill
            nonisolated(unsafe) let session = self.session
            DispatchQueue.global(qos: .userInitiated).async { session.startRunning() }
        }

        func stop() {
            nonisolated(unsafe) let session = self.session
            DispatchQueue.global(qos: .userInitiated).async { session.stopRunning() }
        }

        func metadataOutput(_ output: AVCaptureMetadataOutput, didOutput objects: [AVMetadataObject], from connection: AVCaptureConnection) {
            guard let code = (objects.first as? AVMetadataMachineReadableCodeObject)?.stringValue, code != last else { return }
            last = code
            UINotificationFeedbackGenerator().notificationOccurred(.success)
            found?(code)
        }
    }
}
