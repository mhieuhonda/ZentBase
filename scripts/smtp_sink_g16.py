#!/usr/bin/env python3
"""smtp_sink_g16.py — hứng thư để smoke test G16.

Chạy SMTP plaintext tối giản trên cổng 2525, ghi toàn bộ DATA vào
/tmp/z16/mail-<sốthứtự>.eml rồi trả 250. Chỉ dùng cho dev/test.
"""

import socket
import sys
import os
import time

HOST = "127.0.0.1"
PORT = int(sys.argv[1]) if len(sys.argv) > 1 else 2525
OUT = sys.argv[2] if len(sys.argv) > 2 else "/tmp/z16"


def handle(conn, n):
    f = conn.makefile("rb")
    conn.sendall(b"220 sink ready\r\n")
    data_lines = []
    in_data = False
    while True:
        line = f.readline()
        if not line:
            break
        if in_data:
            if line.strip() == b".":
                # Đánh số theo epoch-ms: chạy lại sink không ghi đè thư cũ và
                # `ls -t` luôn ra thư mới nhất thật.
                seq = int(time.time() * 1000)
                path = os.path.join(OUT, f"mail-{seq}.eml")
                with open(path, "wb") as out:
                    # SMTP dot-stuffing: dòng gửi đi bị nhân đôi chấm đầu.
                    out.write(b"".join(
                        dl[1:] if dl.startswith(b"..") else dl for dl in data_lines
                    ))
                conn.sendall(b"250 accepted\r\n")
                in_data = False
            else:
                data_lines.append(line)
            continue
        cmd = line.strip().upper()
        if cmd.startswith(b"EHLO"):
            conn.sendall(b"250-sink\r\n250 OK\r\n")
        elif cmd.startswith(b"AUTH"):
            conn.sendall(b"235 ok\r\n")
        elif cmd.startswith(b"MAIL") or cmd.startswith(b"RCPT"):
            conn.sendall(b"250 ok\r\n")
        elif cmd.startswith(b"DATA"):
            conn.sendall(b"354 go\r\n")
            in_data = True
            data_lines = []
        elif cmd.startswith(b"QUIT"):
            conn.sendall(b"221 bye\r\n")
            break
        else:
            conn.sendall(b"250 ok\r\n")
    conn.close()


def main():
    os.makedirs(OUT, exist_ok=True)
    srv = socket.socket()
    srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv.bind((HOST, PORT))
    srv.listen(8)
    print(f"sink on {HOST}:{PORT}, out {OUT}", flush=True)
    import threading

    n = 0
    while True:
        conn, _ = srv.accept()
        n += 1
        # Mỗi kết nối một thread: worker của server và curl smoke đến đồng lúc
        # không phải xếp hàng chờ nhau (đã gây deadlock khi sink đơn luồng).
        t = threading.Thread(target=lambda c=conn, i=n: _safe(c, i), daemon=True)
        t.start()

def _safe(conn, i):
    try:
        handle(conn, i)
    except Exception as e:  # noqa: BLE001
        print("err", e, flush=True)


if __name__ == "__main__":
    main()
