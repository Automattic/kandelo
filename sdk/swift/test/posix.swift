import Musl

private final class ReleaseProbe {
    private let recordRelease: () -> Void

    init(_ recordRelease: @escaping () -> Void) {
        self.recordRelease = recordRelease
    }

    deinit {
        recordRelease()
    }
}

@inline(never)
private func releaseObject(_ recordRelease: @escaping () -> Void) {
    withExtendedLifetime(ReleaseProbe(recordRelease)) {}
}

@main
struct PosixSmoke {
    static func main() {
        var released = false
        releaseObject { released = true }
        precondition(released, "ARC did not release the object")

        var descriptors = [Int32](repeating: -1, count: 2)
        let status = descriptors.withUnsafeMutableBufferPointer { pipe($0.baseAddress!) }
        precondition(status == 0, "pipe failed")
        defer {
            _ = close(descriptors[0])
            _ = close(descriptors[1])
        }

        var sent: UInt8 = 42
        var received: UInt8 = 0
        let written = write(descriptors[1], &sent, 1)
        precondition(written == 1, "pipe write failed")
        let receivedCount = read(descriptors[0], &received, 1)
        precondition(receivedCount == 1, "pipe read failed")
        precondition(received == sent, "pipe returned the wrong byte")
        print("Swift ARC and POSIX pipe passed")
    }
}
