//! Freestanding wrapper for the same linked consumers as the native audit.
#![no_std]

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    core::arch::wasm32::unreachable()
}

mod consumer;
