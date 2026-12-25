"""Attacks on the console API and on policies of a noglobe test instance.

    python attack_console.py http://127.0.0.1:9000 ROOT_PASSWORD [TOTP_SECRET]

Only for an instance of your own that holds nothing of value. Needs boto3.
Creates users, policies and the bucket "pentest2". Exit code 1 if any attack
got through.
"""

import base64
import hashlib
import hmac
import http.client
import json
import socket
import struct
import sys
import time
import urllib.parse

import boto3
from botocore.config import Config
from botocore.exceptions import ClientError

base, PW = sys.argv[1:3]
netloc = urllib.parse.urlsplit(base).netloc
name, port = netloc.split(":")
bad = 0


def report(what, ok, detail=""):
    global bad
    bad += not ok
    print(f"{'ok  ' if ok else 'FAIL'} {what}  {str(detail)[:160]}")


def totp(secret, step=0):
    key = base64.b32decode(secret + "=" * (-len(secret) % 8))
    d = hmac.new(key, struct.pack(">Q", int(time.time()) // 30 + step), hashlib.sha1).digest()
    o = d[19] & 15
    return f"{(struct.unpack('>I', d[o:o + 4])[0] & 0x7FFFFFFF) % 10**6:06}"


class Session:
    def __init__(self):
        self.cookie, self.csrf = "", ""

    def call(self, method, path, body=None, raw=None, **headers):
        h = {"host": netloc, "origin": base, "content-type": "application/json", "cookie": self.cookie, "x-csrf-token": self.csrf}
        h.update({k.replace("_", "-"): v for k, v in headers.items()})
        c = http.client.HTTPConnection(name, int(port), timeout=20)
        data = raw if raw is not None else (json.dumps(body).encode() if body is not None else None)
        try:
            c.request(method, "/_noglobe/v1" + path, data, {k: v for k, v in h.items() if v is not None})
            r = c.getresponse()
            text = r.read()
        except (OSError, http.client.HTTPException):
            return 499, {}, {}
        finally:
            c.close()
        hs = {k.lower(): v for k, v in r.getheaders()}
        if "set-cookie" in hs:
            self.cookie = hs["set-cookie"].split(";")[0]
        try:
            j = json.loads(text)
        except ValueError:
            j = {"raw": text[:200].decode("latin1")}
        if isinstance(j, dict) and j.get("csrf_token"):
            self.csrf = j["csrf_token"]
        return r.status, j, hs


root = Session()
s, j, h = root.call("POST", "/auth/login", {"user": "root", "password": PW})
assert s == 200, j
before = root.cookie
if len(sys.argv) > 3:
    s, j, _ = root.call("POST", "/auth/mfa", {"code": totp(sys.argv[3])})
else:
    s, _, _ = root.call("GET", "/iam/users")
    report("root without a second factor cannot administrate", s in (401, 403), s)
    s, j, _ = root.call("POST", "/auth/mfa/enroll/start", {})
    SECRET = j["secret"]
    s, j, _ = root.call("POST", "/auth/mfa/enroll/finish", {"enrollment_token": j["enrollment_token"], "code": totp(SECRET)})
assert s == 200, j
old = Session()
old.cookie, old.csrf = before, root.csrf
report("the session changes with the second factor (fixation)", before != root.cookie and old.call("GET", "/iam/users")[0] == 401)


def ok(r):
    assert 200 <= r[0] < 300, r[:2]
    return r[1]


# A user who may only use pentest2/mine/ and list that part.
ok(root.call("POST", "/buckets", {"name": "pentest2"}))
MINE = {"Version": "2012-10-17", "Statement": [
    {"Effect": "Allow", "Action": "console:Login", "Resource": "*"},
    {"Effect": "Allow", "Action": ["s3:GetObject", "s3:PutObject", "s3:DeleteObject"], "Resource": "arn:aws:s3:::pentest2/mine/*"},
    {"Effect": "Allow", "Action": "s3:ListBucket", "Resource": "arn:aws:s3:::pentest2", "Condition": {"StringLike": {"s3:prefix": "mine/*"}}}]}
s, j, _ = root.call("POST", "/iam/policies", {"name": "PentestMine", "document": json.dumps(MINE)})
assert s < 300, j
MPW = "quite-a-long-passphrase-17"
ok(root.call("POST", "/iam/users", {"name": "mallory", "password": MPW, "policies": ["PentestMine"]}))
ok(root.call("POST", "/iam/users", {"name": "victim", "password": "another-long-passphrase-18"}))
mk = ok(root.call("POST", "/iam/users/mallory/keys", {"description": "pentest"}))
vk = ok(root.call("POST", "/iam/users/victim/keys", {"description": "pentest"}))
rk = ok(root.call("POST", "/iam/users/root/keys", {"description": "pentest"}))


def s3(k):
    return boto3.client("s3", endpoint_url=base, region_name="us-east-1", aws_access_key_id=k["access_key_id"], aws_secret_access_key=k["secret_key"],
                        config=Config(retries={"max_attempts": 1}, s3={"addressing_style": "path"}))


admin, m = s3(rk), s3(mk)
admin.put_object(Bucket="pentest2", Key="private/salary", Body=b"SALARY")
m.put_object(Bucket="pentest2", Key="mine/a", Body=b"mine")


def denied(what, f, *a, **k):
    try:
        r = f(*a, **k)
        report(what, False, r)
    except ClientError as e:
        report(what, e.response["ResponseMetadata"]["HTTPStatusCode"] in (400, 403, 404, 501), e.response["Error"]["Code"])


print("-- policies: a user limited to mine/")
B = {"Bucket": "pentest2"}
denied("read a foreign object", m.get_object, **B, Key="private/salary")
denied("read it through ..", m.get_object, **B, Key="mine/../private/salary")
denied("read its metadata", m.head_object, **B, Key="private/salary")
denied("copy it into the own folder", m.copy_object, **B, Key="mine/x", CopySource="pentest2/private/salary")
denied("copy with an encoded source", m.copy_object, **B, Key="mine/x", CopySource="pentest2/mine%2F..%2Fprivate/salary")
up = m.create_multipart_upload(**B, Key="mine/mp")["UploadId"]
denied("copy it as a part of an upload", m.upload_part_copy, **B, Key="mine/mp", UploadId=up, PartNumber=1, CopySource="pentest2/private/salary")
denied("start an upload elsewhere", m.create_multipart_upload, **B, Key="private/mp")
r = m.delete_objects(**B, Delete={"Objects": [{"Key": "private/salary"}, {"Key": "mine/none"}]})
report("delete it inside a list of keys", any(e["Key"] == "private/salary" and e["Code"] == "AccessDenied" for e in r.get("Errors", [])))
denied("list the whole bucket", m.list_objects_v2, **B)
denied("list with a prefix that only starts alike", m.list_objects_v2, **B, Prefix="min")
denied("list all buckets' uploads", m.list_multipart_uploads, **B)
denied("read the bucket policy", m.get_bucket_policy, **B)
denied("write a bucket policy that allows it", m.put_bucket_policy, **B, Policy=json.dumps({"Version": "2012-10-17", "Statement": [{"Effect": "Allow", "Principal": "*", "Action": "s3:*", "Resource": "arn:aws:s3:::pentest2/*"}]}))
denied("create a bucket", m.create_bucket, Bucket="pentest3")
denied("delete the bucket", m.delete_bucket, **B)
report("the foreign object is still there", admin.get_object(**B, Key="private/salary")["Body"].read() == b"SALARY")

print("-- console: the same user")
u = Session()
s, j, _ = u.call("POST", "/auth/login", {"user": "mallory", "password": MPW})
assert s == 200, j
s, j, _ = u.call("POST", "/auth/mfa/enroll/start", {"current_password": MPW})
if s == 200:
    MSEC = j["secret"]
    s, j, _ = u.call("POST", "/auth/mfa/enroll/finish", {"enrollment_token": j["enrollment_token"], "code": totp(MSEC)})
doc = json.dumps({"Version": "2012-10-17", "Statement": [{"Effect": "Allow", "Action": "*", "Resource": "*"}]})
vid, rid = vk["access_key_id"], rk["access_key_id"]
attempts = [
    ("GET", "/iam/users", None), ("GET", "/iam/users/root", None), ("GET", "/iam/users/victim", None), ("POST", "/iam/users", {"name": "evil", "password": MPW}),
    ("DELETE", "/iam/users/victim", None), ("POST", "/iam/users/victim/password", {"password": MPW}), ("POST", "/iam/users/root/password", {"password": MPW}),
    ("POST", "/iam/users/root/mfa/reset", {}), ("POST", "/iam/users/victim/keys", {}), ("GET", "/iam/users/victim/keys", None), ("GET", "/iam/users/victim/sessions", None),
    ("POST", "/iam/users/mallory/policies", {"name": "AdministratorAccess"}), ("POST", "/iam/groups", {"name": "evil"}),
    ("POST", "/iam/policies", {"name": "PentestMine", "document": doc}), ("DELETE", "/iam/policies/PentestMine", None),
    ("DELETE", f"/iam/keys/{vid}", None), ("POST", f"/iam/keys/{rid}/status", {"status": "inactive"}),
    ("GET", "/iam/identity-providers", None), ("POST", "/iam/identity-provider-test", {"issuer": "http://169.254.169.254/"}),
    ("GET", "/security/overview", None), ("GET", "/security/keys", None), ("GET", "/security/sessions", None), ("GET", "/system/info", None), ("GET", "/cluster", None),
    ("DELETE", "/cluster/nodes/1", None), ("GET", "/buckets/pentest2/object?key=private/salary", None), ("GET", "/buckets/pentest2/download?key=private/salary", None),
    ("GET", "/buckets/pentest2/preview?key=private/salary", None), ("GET", "/buckets/pentest2/objects?prefix=private/", None), ("POST", "/buckets/pentest2/delete", {"prefix": "private/"}),
    ("PUT", "/buckets/pentest2/policy", {"document": doc}), ("DELETE", "/buckets/pentest2", None),
]
for method, path, body in attempts:
    s, j, _ = u.call(method, path, body)
    refused = s in (400, 403, 404)
    if s == 200 and path.endswith("/delete"):
        refused = admin.get_object(**B, Key="private/salary")["Body"].read() == b"SALARY"
    report(f"{method} {path.split('?')[0]}", refused, f"{s} {j.get('error', j) if isinstance(j, dict) else j}")

print("-- a service account cannot do more than its owner")
s, j, _ = u.call("POST", "/iam/users/mallory/keys", {"description": "sa", "policy": doc})
if s < 300:
    denied("service account with an allow-all policy reads a foreign object", s3(j).get_object, **B, Key="private/salary")
else:
    report("creating one is not permitted at all", s == 403, j.get("error"))

print("-- requests forged by other sites")
for what, h in (("other origin", {"origin": "https://evil.example"}), ("null origin", {"origin": "null"}), ("no origin", {"origin": None}), ("no token", {"x_csrf_token": None}),
                ("wrong token", {"x_csrf_token": "A" * 43}), ("another session's token", {"x_csrf_token": root.csrf}), ("form content type", {"content_type": "text/plain"})):
    s, j, _ = u.call("POST", "/auth/logout" if what != "form content type" else "/iam/simulate", {"user": "mallory", "action": "s3:GetObject", "resource": "x"}, **h)
    report(what, s in (400, 401, 403, 415), s)
s, _, h = u.call("GET", "/auth/session", origin="https://evil.example")
report("no permission for other sites to read answers", "access-control-allow-origin" not in h)

print("-- sign-in")
def timing(user, n=6):
    t = []
    for _ in range(n):
        a = time.perf_counter()
        r = Session().call("POST", "/auth/login", {"user": user, "password": "wrong-wrong-wrong"})
        t.append(time.perf_counter() - a)
        last = r
    return sorted(t)[n // 2], last
t1, r1 = timing("victim", 3)
t2, r2 = timing("nobody-here", 3)
report("known and unknown users look the same", r1[0] == r2[0] and r1[1].get("message") == r2[1].get("message") and abs(t1 - t2) < 0.5 * max(t1, t2), f"{t1 * 1000:.0f} ms, {t2 * 1000:.0f} ms, {r1[0]}")
seen = []
for i in range(25):
    s, j, _ = Session().call("POST", "/auth/login", {"user": "victim", "password": f"guess-number-{i:04}"})
    seen.append(s)
    if s == 429:
        break
report("guessing passwords is stopped", 429 in seen, f"after {len(seen)} more attempts")
time.sleep(1)
code = totp(SECRET) if len(sys.argv) <= 3 else totp(sys.argv[3])
gone = Session()
gone.cookie, gone.csrf = u.cookie, u.csrf
u.call("POST", "/auth/logout", {})
report("a session is dead after signing out", gone.call("GET", "/auth/session")[0] == 401)

print("-- input")
for what, raw in (("deeply nested JSON", b"[" * 200_000), ("16 MiB of JSON", b'{"user":"' + b"a" * (16 << 20) + b'"}'), ("invalid UTF-8", b'{"user":"\xff\xfe","password":"x"}')):
    a = time.time()
    s, _, _ = root.call("POST", "/iam/policy-check", raw=raw)
    report(what, 400 <= s < 500 and time.time() - a < 2, s)
for n in ("<img src=x onerror=alert(1)>", "../root", "a/b", "", "a" * 500, "root", "ROOT", "r\u043eot"):
    s, j, _ = root.call("POST", "/iam/users", {"name": n, "password": MPW})
    report(f"user name {n[:30]!r} refused", 400 <= s < 500, f"{s} {j.get('error')}")
for p in ("/_noglobe/console/../../../../etc/passwd", "/_noglobe/console/%2e%2e/%2e%2e/%2e%2e/etc/passwd", "/_noglobe/console/..%5c..%5cetc", "/_noglobe/v1/..%2f..%2fmetrics", "/metrics", "/_noglobe/metrics"):
    c = http.client.HTTPConnection(name, int(port), timeout=10)
    c.request("GET", p)
    r = c.getresponse()
    data = r.read()
    report(f"GET {p}", b"root:" not in data and b"# HELP" not in data and b"noglobe_disk" not in data, r.status)
    c.close()
a = time.time()
socks = []
for _ in range(100):
    s = socket.create_connection((name, int(port)), timeout=5)
    s.sendall(f"POST /_noglobe/v1/auth/login HTTP/1.1\r\nhost: {netloc}\r\norigin: {base}\r\ncontent-type: application/json\r\ncontent-length: 100\r\n\r\n{{".encode())
    socks.append(s)
a = time.time()
s, _, _ = root.call("GET", "/auth/session")
report("100 sign-ins that never finish", s == 200 and time.time() - a < 1, f"{time.time() - a:.3f} s")
for x in socks:
    x.close()

admin.abort_multipart_upload(**B, Key="mine/mp", UploadId=up)
print(f"\n{bad} attack(s) got through" if bad else "\nno attack got through")
sys.exit(bad > 0)
