# Discord 语音依赖核对

相对 origin/main 的 896b8069，按 Cargo.lock 中的包名和版本取差集，逐一核对 133 个新增 registry 包的 Cargo.toml 的 package.license，包括非本机目标及锁文件中未激活的可选包。保留原声明（旧式 / 表示二选一），没有 GPL、AGPL 或缺失声明。开启语音的 Linux 依赖树只有 serenity-voice-model，没有 serenity 或 twilight-gateway 客户端。关闭语音不编译 songbird。

另有工作区已有的直接依赖：deepseek-code-asr（本项目 Apache-2.0，使用本地 crates/tinyasr，Apache-2.0），测试读 WAV 的 hound 3.5.1（Apache-2.0）。未引入 crates.io 的 tinyasr。权重另见[本地转写](local-asr.md)。

libopus_sys 自带的 Opus 源码另按 opus/COPYING（BSD 三条款及专利说明）。发布含语音的二进制时，保留适用的第三方版权、许可与免责声明；MPL-2.0 是文件级许可，需告知接收者如何取得相应版本的 MPL 组件源码（含如有的修改），不能把这些组件改标为 Apache-2.0。本次未修改第三方源码。

- **Apache-2.0** (24)：`core-models-0.0.5`、`hax-lib-0.3.6`、`hax-lib-macros-0.3.6`、`hax-lib-macros-types-0.3.6`、`libcrux-aead-0.0.7`、`libcrux-aesgcm-0.0.7`、`libcrux-chacha20poly1305-0.0.7`、`libcrux-curve25519-0.0.6`、`libcrux-ecdh-0.0.6`、`libcrux-hacl-rs-0.0.4`、`libcrux-hkdf-0.0.6`、`libcrux-hmac-0.0.6`、`libcrux-intrinsics-0.0.6`、`libcrux-kem-0.0.7`、`libcrux-macros-0.0.3`、`libcrux-ml-kem-0.0.8`、`libcrux-p256-0.0.6`、`libcrux-platform-0.0.3`、`libcrux-poly1305-0.0.5`、`libcrux-secrets-0.0.5`、`libcrux-sha2-0.0.6`、`libcrux-sha3-0.0.8`、`libcrux-traits-0.0.6`、`rusty_pool-0.7.0`
- **Apache-2.0 OR ISC OR MIT** (2)：`rustls-0.22.4`、`rustls-native-certs-0.8.5`
- **Apache-2.0 OR MIT** (15)：`base16ct-0.2.0`、`crypto-bigint-0.5.5`、`ecdsa-0.16.9`、`elliptic-curve-0.13.8`、`k256-0.13.4`、`nohash-hasher-0.2.0`、`p256-0.13.2`、`p384-0.13.1`、`pem-rfc7468-0.7.0`、`primeorder-0.13.6`、`rfc6979-0.4.0`、`sec1-0.7.3`、`secrecy-0.8.0`、`tls_codec-0.4.2`、`tls_codec_derive-0.4.2`
- **Apache-2.0/MIT** (3)：`flume-0.11.1`、`parking_lot-0.11.2`、`parking_lot_core-0.8.6`
- **BSD-3-Clause** (3)：`instant-0.1.13`、`sha1_smol-1.0.1`、`x25519-dalek-2.0.1`
- **ISC** (10)：`discortp-0.6.0`、`rustls-webpki-0.102.8`、`serenity-0.12.5`、`serenity-voice-model-0.3.0`、`songbird-0.6.1`、`stream_lib-0.5.2`、`twilight-gateway-0.17.1`、`twilight-gateway-queue-0.17.0`、`twilight-model-0.17.1`、`typemap_rev-0.3.0`
- **MIT** (32)：`convert_case-0.4.0`、`darling-0.10.2`、`darling_core-0.10.2`、`darling_macro-0.10.2`、`dashmap-6.2.1`、`davey-0.1.5`、`derive_more-0.99.20`、`fluvio-wasm-timer-0.2.5`、`libopus_sys-0.3.3`、`loom-0.5.6`、`no-std-net-0.6.0`、`openmls-0.8.3`、`openmls_basic_credential-0.5.0`、`openmls_memory_storage-0.5.0`、`openmls_rust_crypto-0.5.1`、`openmls_traits-0.5.0`、`ordered-float-2.10.1`、`patricia_tree-0.8.0`、`redox_syscall-0.2.16`、`rubato-0.16.2`、`schannel-0.1.31`、`serde-aux-4.7.0`、`serde-value-0.7.0`、`serde_cow-0.1.2`、`strsim-0.9.3`、`strum-0.17.1`、`strum_macros-0.17.1`、`tokio-tungstenite-0.21.0`、`tokio-tungstenite-0.26.2`、`tokio-websockets-0.11.4`、`tokio-websockets-0.13.4`、`tracing-futures-0.2.5`
- **MIT OR Apache-2.0** (19)：`enum-map-2.7.3`、`enum-map-derive-0.17.0`、`heck-0.3.3`、`hex-literal-0.3.4`、`hls_m3u8-0.4.2`、`nonmax-0.5.5`、`openssl-probe-0.2.2`、`pbkdf2-0.12.2`、`pin-utils-0.1.1`、`proc-macro-error-attr2-2.0.0`、`proc-macro-error2-2.0.1`、`salsa20-0.10.2`、`scrypt-0.11.0`、`serde_bytes-0.11.19`、`shorthand-0.1.1`、`simdutf8-0.1.5`、`tungstenite-0.21.0`、`tungstenite-0.26.2`、`windows-0.48.0`
- **MIT/Apache-2.0** (15)：`derivative-2.2.0`、`derive_builder-0.9.0`、`derive_builder_core-0.9.0`、`ff-0.13.1`、`generator-0.7.5`、`group-0.13.0`、`opus2-0.4.0`、`pnet_base-0.34.0`、`pnet_macros-0.34.0`、`pnet_macros_support-0.34.0`、`ringbuf-0.4.8`、`scoped-tls-1.0.1`、`stable-vec-0.4.3`、`streamcatcher-1.0.1`、`tokio-rustls-0.25.0`
- **MPL-2.0** (8)：`hpke-rs-0.6.1`、`hpke-rs-crypto-0.6.1`、`hpke-rs-libcrux-0.6.1`、`hpke-rs-rust-crypto-0.6.1`、`symphonia-0.5.5`、`symphonia-codec-pcm-0.5.5`、`symphonia-core-0.5.5`、`symphonia-metadata-0.5.5`
- **Unlicense OR MIT OR Apache-2.0** (2)：`from_map-0.1.0`、`hashmap_derive-0.1.0`
- **Zlib** (1)：`nanorand-0.7.0`
