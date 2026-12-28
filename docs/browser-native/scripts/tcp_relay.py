# Plain TCP relay used to put a loopback-only Chrome debugging port behind a LAN address in the remote-endpoint tests.
# Usage: python3 -I tcp_relay.py LISTEN_HOST LISTEN_PORT TARGET_HOST TARGET_PORT
import socket, sys, threading
lh, lp, th, tp = sys.argv[1], int(sys.argv[2]), sys.argv[3], int(sys.argv[4])
def pump(a, b):
    try:
        while True:
            d = a.recv(65536)
            if not d: break
            b.sendall(d)
    except OSError: pass
    finally:
        for s in (a, b):
            try: s.shutdown(socket.SHUT_RDWR)
            except OSError: pass
srv = socket.socket(); srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
srv.bind((lh, lp)); srv.listen(16)
while True:
    c, peer = srv.accept(); print("conn", peer, flush=True)
    u = socket.create_connection((th, tp))
    threading.Thread(target=pump, args=(c, u), daemon=True).start()
    threading.Thread(target=pump, args=(u, c), daemon=True).start()
