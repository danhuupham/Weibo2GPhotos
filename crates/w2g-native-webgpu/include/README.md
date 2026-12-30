# Dawn SDK headers

Nine files (unmodified upstream bytes) are the transitive includes used by
`DawnNative.h` in Google's [Dawn v20260916.214021 headers release](https://github.com/google/dawn/releases/tag/v20260916.214021),
the revision pinned by ONNX Runtime v1.31.0. Upstream release asset
`dawn-headers-202b044ac73a82216bf1e8e706138bb7aedd3a15.tar.gz`, SHA-256
`61977ec2a8fbd1b385f67d07aa183eca454c6ee0374172881effdc3dfbe594d4`.
The tenth header, [D3DBackend.h](https://github.com/google/dawn/blob/202b044ac73a82216bf1e8e706138bb7aedd3a15/include/dawn/native/D3DBackend.h), is copied unmodified from the same source revision (SHA-256
`d1f0170718aa7db4818deaa8884e25413710b847d05fe464d12127720f105a09`).
Preserve directory names and recheck the bridge against both distributed Dawn
libraries on upgrades. No build-time header fetch or additional runtime is used.
See [the upstream license](LICENSE).
