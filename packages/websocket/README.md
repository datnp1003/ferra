# websocket

RFC 6455 helpers: `accept_key` (SHA-1 + base64, verified against the RFC example), `handshake_request`/`handshake_response`, `encode_frame`/`decode_frame` (masking, 16-bit lengths; 64-bit lengths rejected). Transport is the caller's `std::net::TcpStream`/`TcpListener`: send the handshake, then frames. No `websockets` peer was installed on the build host, so interop is fixture-tested only, not live-tested.
