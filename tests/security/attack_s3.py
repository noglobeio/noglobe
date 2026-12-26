"""Attacks on the S3 side of a noglobe test instance.

    python attack_s3.py http://127.0.0.1:9000 ACCESS_KEY SECRET_KEY

Only for an instance of your own that holds nothing of value: it creates and
deletes the bucket "pentest". Prints one line per attack; exit code 1 if any
of them got through.
"""

import base64
import datetime
import hashlib
import hmac
import http.client
import socket
import sys
import time
import urllib.parse

base, AK, SK = sys.argv[1:4]
host = urllib.parse.urlsplit(base).netloc
name, port = host.split(":")
bad = 0


def report(what, ok, detail=""):
    global bad
    bad += not ok
    print(f"{'ok  ' if ok else 'FAIL'} {what}{'  ' + str(detail)[:150] if detail or not ok else ''}")


def mac(key, text):
    return hmac.new(key, text.encode(), hashlib.sha256).digest()


def signed(method, path, query="", body=b"", ak=AK, sk=SK, at=None, extra=None, payload=None, region="us-east-1"):
    """Headers of a correctly signed request (unless told otherwise)."""
    at = at or datetime.datetime.now(datetime.timezone.utc)
    stamp, day = at.strftime("%Y%m%dT%H%M%SZ"), at.strftime("%Y%m%d")
    payload = payload or hashlib.sha256(body).hexdigest()
    h = {"host": host, "x-amz-date": stamp, "x-amz-content-sha256": payload, **(extra or {})}
    names = ";".join(sorted(h))
    canon = "\n".join([method, path, query, "".join(f"{k}:{h[k]}\n" for k in sorted(h)), names, payload])
    scope = f"{day}/{region}/s3/aws4_request"
    text = f"AWS4-HMAC-SHA256\n{stamp}\n{scope}\n{hashlib.sha256(canon.encode()).hexdigest()}"
    key = mac(mac(mac(mac(b"AWS4" + sk.encode(), day), region), "s3"), "aws4_request")
    sig = hmac.new(key, text.encode(), hashlib.sha256).hexdigest()
    h["authorization"] = f"AWS4-HMAC-SHA256 Credential={ak}/{scope}, SignedHeaders={names}, Signature={sig}"
    return h


def send(method, path, headers, body=b"", query=""):
    c = http.client.HTTPConnection(name, int(port), timeout=20)
    c.putrequest(method, path + ("?" + query if query else ""), skip_host=True, skip_accept_encoding=True)
    for k, v in headers.items():
        c.putheader(k, v)
    if body or method in ("PUT", "POST"):
        c.putheader("content-length", str(len(body)))
    try:
        c.endheaders(body)
    except (BrokenPipeError, ConnectionResetError):
        pass  # refused before everything was sent; the answer may be there
    try:
        r = c.getresponse()
    except (OSError, http.client.HTTPException):
        return 499, {}, b""  # closed without an answer
    data = r.read()
    c.close()
    return r.status, dict(r.getheaders()), data


def call(method, path, body=b"", query="", **kw):
    return send(method, path, signed(method, path, query, body, **kw), body, query)


def raw(data, wait=3.0, shut=False):
    s = socket.create_connection((name, int(port)), timeout=wait)
    s.settimeout(wait)
    out = b""
    try:
        s.sendall(data)
        if shut:
            s.shutdown(socket.SHUT_WR)
        while chunk := s.recv(65536):
            out += chunk
    except OSError:
        pass
    s.close()
    return out


def codes(answer):
    return [line.split()[1].decode() for line in answer.split(b"\r\n") if line.startswith(b"HTTP/1.1 ")]


SECRET = b"the secret content"
assert call("PUT", "/pentest")[0] in (200, 409)
assert call("PUT", "/pentest/secret", SECRET)[0] == 200


def refused(what, r):
    status, _, data = r
    report(what, 400 <= status < 500 and SECRET not in data, status)


print("-- identity")
refused("no signature", send("GET", "/pentest/secret", {"host": host}))
refused("wrong secret", call("GET", "/pentest/secret", sk="x" * 40))
refused("unknown access key", call("GET", "/pentest/secret", ak="NGAAAAAAAAAAAAAAAAAA"))
refused("empty secret and key", call("GET", "/pentest/secret", ak="", sk=""))
h = signed("GET", "/pentest/other")
refused("signature of another path", send("GET", "/pentest/secret", h))
h = signed("HEAD", "/pentest/secret")
refused("signature of another method", send("GET", "/pentest/secret", h))
h = signed("GET", "/pentest/secret")
refused("query added after signing", send("GET", "/pentest/secret", h, query="versionId=x"))
now = datetime.datetime.now(datetime.timezone.utc)
refused("replay of a 16 minute old request", call("GET", "/pentest/secret", at=now - datetime.timedelta(minutes=16)))
refused("request from the future", call("GET", "/pentest/secret", at=now + datetime.timedelta(minutes=16)))
refused("signature for another region", call("GET", "/pentest/secret", region="eu-west-1"))
h = signed("GET", "/pentest/secret")
h["authorization"] = h["authorization"].replace("SignedHeaders=host;", "SignedHeaders=")
refused("host left out of the signed headers", send("GET", "/pentest/secret", h))
h = signed("GET", "/pentest/secret")
h["x-amz-security-token"] = "abc"
refused("unsigned x-amz header added", send("GET", "/pentest/secret", h))
refused("signature version 2", send("GET", "/pentest/secret", {"host": host, "date": "x", "authorization": f"AWS {AK}:abcd"}))
h = signed("PUT", "/pentest/changed", body=b"good")
refused("body changed after signing", send("PUT", "/pentest/changed", h, b"evil"))
report("  and nothing was stored", call("GET", "/pentest/changed")[0] == 404)


def presign(expires, path="/pentest/secret", method="GET", at=None):
    at = at or datetime.datetime.now(datetime.timezone.utc)
    stamp, day = at.strftime("%Y%m%dT%H%M%SZ"), at.strftime("%Y%m%d")
    q = {
        "X-Amz-Algorithm": "AWS4-HMAC-SHA256",
        "X-Amz-Credential": f"{AK}/{day}/us-east-1/s3/aws4_request",
        "X-Amz-Date": stamp,
        "X-Amz-Expires": str(expires),
        "X-Amz-SignedHeaders": "host",
    }
    query = "&".join(f"{k}={urllib.parse.quote(v, safe='-_.~')}" for k, v in sorted(q.items()))
    canon = f"{method}\n{path}\n{query}\nhost:{host}\n\nhost\nUNSIGNED-PAYLOAD"
    text = f"AWS4-HMAC-SHA256\n{stamp}\n{day}/us-east-1/s3/aws4_request\n{hashlib.sha256(canon.encode()).hexdigest()}"
    key = mac(mac(mac(mac(b"AWS4" + SK.encode(), day), "us-east-1"), "s3"), "aws4_request")
    return query + "&X-Amz-Signature=" + hmac.new(key, text.encode(), hashlib.sha256).hexdigest()


get = lambda q, m="GET", p="/pentest/secret", b=b"": send(m, p, {"host": host}, b, q)
report("a presigned address works", get(presign(60))[2] == SECRET)
refused("presigned address, expired", get(presign(1, at=now - datetime.timedelta(seconds=30))))
refused("presigned address, valid for 8 days", get(presign(8 * 86400)))
refused("presigned address, negative validity", get(presign(-5)))
refused("presigned address, longer validity written in", get(presign(60).replace("Expires=60", "Expires=6000")))
refused("presigned address, used to delete", get(presign(60), "DELETE"))
refused("presigned address, used for another key", get(presign(60), p="/pentest/other"))
refused("presigned address, signature given twice", get(presign(60) + "&X-Amz-Signature=00"))

print("-- names and paths")
for key in ("../../../../etc/passwd", "a/../../secret", "..", ".", "./x", "a//b", "/abs", "a\\..\\b", "nul\x00byte", "line\nbreak", "\u202egpj.exe", "%2e%2e%2fsecret", "x" * 1024):
    p = "/pentest/" + urllib.parse.quote(key, safe="/-_.~")
    body = b"value of " + key.encode()[:40]
    s, _, _ = call("PUT", p, body)
    if s == 200:
        s2, _, back = call("GET", p)
        _, _, listing = call("GET", "/pentest", query="encoding-type=url&list-type=2")
        ok = back == body and urllib.parse.quote(key, safe="/-_.~*").encode()[:30] in listing.replace(b"%20", b"+").replace(b"+", b"%20")
        report(f"key {key[:24]!r} is just a name", s2 == 200 and back == body, "" if ok else "listed differently")
        call("DELETE", p)
    else:
        report(f"key {key[:24]!r} refused", 400 <= s < 500, s)
report("the original object is untouched", call("GET", "/pentest/secret")[2] == SECRET)
for b in ("..", "_noglobe", "a" * 64, "UPPER", "a..b", "192.168.1.1", "x%2fy"):
    s, _, _ = call("PUT", "/" + b)
    report(f"bucket name {b[:20]!r} refused", 400 <= s < 500, s)
refused("key longer than 1024 bytes", call("PUT", "/pentest/" + "x" * 1025, b"x"))

print("-- documents")
bomb = b'<?xml version="1.0"?><!DOCTYPE d [<!ENTITY a "aaaaaaaaaa">' + b"".join(
    b'<!ENTITY %c "%s">' % (98 + i, (b"&%c;" % (97 + i)) * 10) for i in range(9)) + b"]><Delete><Object><Key>&j;</Key></Object></Delete>"
xxe = b'<?xml version="1.0"?><!DOCTYPE d [<!ENTITY x SYSTEM "file:///etc/passwd">]><Delete><Object><Key>&x;</Key></Object></Delete>'
deep = b"<Delete>" + b"<a>" * 100_000 + b"</Delete>"
for what, doc in (("entity expansion", bomb), ("external entity", xxe), ("100,000 nested elements", deep), ("not XML", b"\xff\xfe\x00"), ("empty", b"")):
    t = time.time()
    extra = {"content-md5": base64.b64encode(hashlib.md5(doc).digest()).decode()}
    s, _, data = call("POST", "/pentest", doc, "delete=", extra=extra)
    report(f"delete document: {what}", 400 <= s < 500 and b"root:" not in data and time.time() - t < 2, s)
s, _, data = call("POST", "/pentest", b"x" * (9 << 20), "delete=")
report("delete document of 9 MiB", 400 <= s < 500, s)
s, _, _ = call("PUT", "/pentest", b"{" * 200_000, "policy=")
report("policy of 200,000 brackets", 400 <= s < 500, s)

print("-- response splitting, scripts in answers")
s, h, data = call("GET", "/pentest/" + urllib.parse.quote("<script>alert(1)</script>"))
report("names are escaped in errors", b"<script>" not in data, s)
s, h, _ = call("GET", "/pentest/secret", query="response-content-type=" + urllib.parse.quote("text/html\r\nx-evil: 1", safe=""))
report("line breaks in response overrides", "x-evil" not in {k.lower() for k in h}, s)
call("PUT", "/pentest/page.html", b"<script>alert(1)</script>", extra={"content-type": "text/html"})
s, h, _ = call("GET", "/pentest/page.html")
low = {k.lower(): v for k, v in h.items()}
report("stored pages cannot run scripts", "sandbox" in low.get("content-security-policy", "") and low.get("x-content-type-options") == "nosniff", low.get("content-security-policy"))
s, h, data = call("GET", "/pentest/none")
report("no version or path in errors", b"/data" not in data and b"src/" not in data and not any(c.isdigit() for c in {k.lower(): v for k, v in h.items()}.get("server", "")))

print("-- protocol")
g = signed("GET", "/pentest/secret")
head = "".join(f"{k}: {v}\r\n" for k, v in g.items())
smuggled = f"GET /pentest/secret HTTP/1.1\r\n{head}\r\n"
two = lambda x: f"POST /pentest?delete HTTP/1.1\r\nhost: {host}\r\n{x}\r\n".encode()
a = raw(two(f"content-length: {len(smuggled) + 5}\r\ntransfer-encoding: chunked\r\n") + b"0\r\n\r\n" + smuggled.encode())
report("content-length together with chunked", SECRET not in a, codes(a))
a = raw(two("content-length: 4\r\ncontent-length: 0\r\n") + b"abcd")
report("two different content-lengths", codes(a)[:1] == ["400"], codes(a))
a = raw(two("transfer-encoding: xchunked\r\n") + b"0\r\n\r\n")
report("unknown transfer-encoding", codes(a)[:1] and codes(a)[0][0] == "4", codes(a))
a = raw(two("content-length: -1\r\n"))
report("negative content-length", codes(a)[:1] == ["400"], codes(a))
a = raw(b"GET / HTTP/1.1\r\nhost: x\r\n" + b"".join(b"h%d: %s\r\n" % (i, b"v" * 1000) for i in range(2000)) + b"\r\n")
report("2 MB of headers", not codes(a) or codes(a)[0][0] == "4", codes(a))
a = raw(b"GET /" + b"a" * 5_000_000 + b" HTTP/1.1\r\n\r\n")
report("5 MB address", not codes(a) or codes(a)[0][0] == "4", codes(a))
a = raw(b"\x16\x03\x01" + bytes(500), shut=True)
report("binary garbage", not codes(a) or codes(a)[0][0] == "4", codes(a))
h = signed("PUT", "/pentest/short", payload="UNSIGNED-PAYLOAD")
a = raw(b"PUT /pentest/short HTTP/1.1\r\n" + "".join(f"{k}: {v}\r\n" for k, v in h.items()).encode() + b"content-length: 1000\r\n\r\nonly this", shut=True)
time.sleep(0.3)
report("an upload that breaks off stores nothing", call("GET", "/pentest/short")[0] == 404, codes(a))
s, _, _ = send("PUT", "/pentest/huge", {**signed("PUT", "/pentest/huge", payload="UNSIGNED-PAYLOAD"), "x-amz-decoded-content-length": "99999999999999999999"}, b"x")
report("absurd decoded length", 400 <= s < 500, s)
s, h, data = call("GET", "/pentest/secret", extra={"range": "bytes=" + ",".join("0-" for _ in range(1000))})
report("1000 overlapping ranges", len(data) <= len(SECRET), s)
for r in ("bytes=99999999999999999999-", "bytes=-0", "bytes=5-2", "bytes=a-b"):
    s, _, data = call("GET", "/pentest/secret", extra={"range": r})
    report(f"range {r}", s in (200, 206, 400, 416) and len(data) < 1000, s)

print("-- settings of a bucket, tags, keys of the client")
bomb = '<!DOCTYPE x [<!ENTITY a "aaaaaaaaaa"><!ENTITY b "&a;&a;&a;&a;&a;&a;&a;&a;"><!ENTITY f SYSTEM "file:///etc/passwd">]>'
ns = 'xmlns="http://s3.amazonaws.com/doc/2006-03-01/"'
for what, root in (("tagging", "Tagging"), ("cors", "CORSConfiguration"), ("replication", "ReplicationConfiguration"), ("notification", "NotificationConfiguration")):
    s, _, d = call("PUT", "/pentest", f"{bomb}<{root} {ns}><X>&f;&b;</X></{root}>".encode(), f"{what}=")
    report(f"entities in a {what} document", s == 400 and b"root:" not in d, s)
note = f"<NotificationConfiguration {ns}><QueueConfiguration><Id>x</Id><Queue>%s</Queue><Event>s3:ObjectCreated:*</Event></QueueConfiguration></NotificationConfiguration>"
for what, to in (("an address of one's own", "http://169.254.169.254/latest"), ("a target that does not exist", "arn:noglobe:sqs:::nobody")):
    s, _, _ = call("PUT", "/pentest", (note % to).encode(), "notification=")
    report(f"notifications to {what}", s == 400, s)
for tags in ("a=1&a=2", "=x", "&".join(f"k{i}=v" for i in range(11)), "a=" + "x" * 257, "a=%ff"):
    s, _, _ = call("PUT", "/pentest/tagged", b"x", extra={"x-amz-tagging": tags})
    report(f"tags {tags[:24]!r}", s == 400, s)
s, _, _ = call("PUT", "/pentest/tagged", b"x", extra={"x-amz-tagging": "a=b%0d%0aX-Evil:%201"})
_, h, _ = call("GET", "/pentest/tagged")
report("line breaks in a tag", not any(k.lower() == "x-evil" for k in h), s)

preflight = {"host": host, "origin": "https://evil.example", "access-control-request-method": "PUT"}
a, b = send("OPTIONS", "/pentest/x", preflight), send("OPTIONS", "/no-such-bucket/x", preflight)
allowed = lambda h: any("allow-origin" in k.lower() for k in h)
report("other web sites without a CORS rule", a[0] == 403 and not allowed(a[1]), a[0])
report("a preflight does not tell which buckets exist", a[0] == b[0] and a[2].count(b"<") == b[2].count(b"<"), (a[0], b[0]))
s, h, _ = send("OPTIONS", "/_noglobe/v1/buckets", preflight)
report("other web sites and the console API", not allowed(h), s)


def customer(key, md5=None, prefix="x-amz-"):
    p = prefix + "server-side-encryption-customer-"
    return {p + "algorithm": "AES256", p + "key": base64.b64encode(key).decode(), p + "key-md5": md5 or base64.b64encode(hashlib.md5(key).digest()).decode()}


mine = b"k" * 32
s, h, _ = call("PUT", "/pentest/vault", SECRET, extra=customer(mine))
report("the ETag does not give away content encrypted by the client's key", s == 200 and hashlib.md5(SECRET).hexdigest() not in str(h), s)
for what, extra in (("without the key", {}), ("with another key", customer(b"z" * 32)), ("with a wrong checksum", customer(mine, "AAAAAAAAAAAAAAAAAAAAAA==")), ("with a short key", customer(b"k" * 16))):
    s, _, d = call("GET", "/pentest/vault", extra=extra)
    report(f"reading it {what}", s in (400, 403) and SECRET not in d, s)
s, _, _ = call("PUT", "/pentest/stolen", extra={"x-amz-copy-source": "/pentest/vault"})
report("copying it without the key", s in (400, 403), s)
report("reading it with the key", call("GET", "/pentest/vault", extra=customer(mine))[2] == SECRET)
for k in ("tagged", "vault", "stolen"):
    call("DELETE", "/pentest/" + k)

print("-- multipart")
s, _, d = call("POST", "/pentest/mp", query="uploads=")
upload = d.split(b"<UploadId>")[1].split(b"<")[0].decode()
q = f"partNumber=1&uploadId={upload}"
refused("part of an upload under another key", call("PUT", "/pentest/other", b"x", q))
refused("part number 0", call("PUT", "/pentest/mp", b"x", f"partNumber=0&uploadId={upload}"))
refused("part number 10001", call("PUT", "/pentest/mp", b"x", f"partNumber=10001&uploadId={upload}"))
refused("invented upload id", call("PUT", "/pentest/mp", b"x", "partNumber=1&uploadId=" + "0" * len(upload)))
refused("complete with parts never sent", call("POST", "/pentest/mp", b"<CompleteMultipartUpload><Part><PartNumber>1</PartNumber><ETag>x</ETag></Part></CompleteMultipartUpload>", f"uploadId={upload}"))
call("DELETE", "/pentest/mp", query=f"uploadId={upload}")

print("-- exhaustion")
socks = []
for _ in range(500):
    s = socket.create_connection((name, int(port)), timeout=5)
    s.sendall(b"GET / HTTP/1.1\r\nhost: x\r\nx-slow: ")
    socks.append(s)
t = time.time()
ok = call("GET", "/pentest/secret")[2] == SECRET
report("500 clients that never finish their request", ok and time.time() - t < 1, f"{time.time() - t:.3f} s")
for s in socks:
    s.close()

for key in ("secret", "page.html"):
    call("DELETE", "/pentest/" + key)
report("cleaned up", call("DELETE", "/pentest")[0] == 204)
print(f"\n{bad} attack(s) got through" if bad else "\nno attack got through")
sys.exit(bad > 0)
