//! `libvirtualthere.so`: the Rust half of the VirtualThere Android server app.
//!
//! The Kotlin app (package `dev.virtualthere.server`) talks to it through the JNI exports of
//! the class `dev.virtualthere.server.Native`, see [`jni_api`]. The library owns a tokio runtime,
//! runs the USB/IP server from `vt-server`, wraps the file descriptors of Android
//! `UsbDeviceConnection`s with `vt-backend-usbfs` and exports them.

pub mod busid;
pub mod engine;
pub mod jni_api;
pub mod logbuf;
