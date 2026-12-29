#[cfg(feature = "jemalloc")]
use tikv_jemallocator::Jemalloc;

#[cfg(feature = "jemalloc")]
#[global_allocator]
static GLOBAL: Jemalloc = Jemalloc;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    jxl_image_rs_integration::register_image_decoding_hook();
    heifer::image_crate::register_image_decoder_hooks();
    astrofarer::main()
}
