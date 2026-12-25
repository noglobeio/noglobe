#!/usr/bin/env python3
"""Kill nodes of the compose cluster while clients write, then check that every
acknowledged write is still there and correct, on every node.

  ACCESS_KEY=... SECRET_KEY=... python3 tests/chaos/failover.py [rounds]

Needs boto3 and the cluster from deploy/compose. Only touches its own bucket."""
import hashlib, os, random, subprocess, sys, threading, time
import boto3
from botocore.config import Config

PORTS = [9101, 9102, 9103]
cfg = Config(s3={"addressing_style": "path"}, retries={"max_attempts": 1}, connect_timeout=2, read_timeout=20)
def client(port):
    return boto3.client("s3", endpoint_url=f"http://127.0.0.1:{port}", region_name="us-east-1", config=cfg,
        aws_access_key_id=os.environ["ACCESS_KEY"], aws_secret_access_key=os.environ["SECRET_KEY"])
def docker(*a):
    return subprocess.run(["docker", *a], check=True, capture_output=True, text=True).stdout

bucket = f"chaos-{int(time.time())}"
rounds = int(sys.argv[1]) if len(sys.argv) > 1 else 4
client(PORTS[0]).create_bucket(Bucket=bucket)
stop = threading.Event()
lock = threading.Lock()
done, errors, times = {}, 0, []

def writer(w):
    global errors
    rnd, n, cs = random.Random(w), 0, [client(p) for p in PORTS]
    while not stop.is_set():
        size = rnd.choice([10, 3000, 16384, 16385, 200_000, 1 << 20])
        body = rnd.randbytes(size)
        key, n = f"w{w}/{n}", n + 1
        order = rnd.sample(cs, 3)  # like a client behind a load balancer
        for c in order:
            try:
                c.put_object(Bucket=bucket, Key=key, Body=body)
                with lock:
                    done[key] = hashlib.sha256(body).hexdigest()
                    times.append(time.monotonic())
                break
            except Exception:
                with lock:
                    errors += 1

threads = [threading.Thread(target=writer, args=(w,)) for w in range(8)]
[t.start() for t in threads]
time.sleep(3)
for r in range(rounds):
    # The first round hits node 1, the first leader; then random nodes.
    victim = f"noglobe-node{1 if r == 0 else random.randint(1, 3)}-1"
    t0 = time.monotonic()
    docker("kill", "--signal", "KILL", victim)
    time.sleep(4)
    docker("start", victim)
    while docker("inspect", "-f", "{{.State.Health.Status}}", victim).strip() != "healthy":
        time.sleep(0.5)
    with lock:
        near = sorted(t for t in times if t > t0 - 1)
    gap = max((b - a for a, b in zip(near, near[1:])), default=0)
    print(f"round {r + 1}: killed {victim}; longest pause without a finished write {gap:.2f} s", flush=True)
stop.set()
[t.join() for t in threads]

bad = []
def check(port, keys):
    c = client(port)
    for k in keys:
        try:
            got = hashlib.sha256(c.get_object(Bucket=bucket, Key=k)["Body"].read()).hexdigest()
        except Exception as e:
            got = str(e)
        if got != done[k]:
            bad.append((port, k, got))
keys = list(done)
checks = [threading.Thread(target=check, args=(p, keys[i::4])) for p in PORTS for i in range(4)]
[t.start() for t in checks]; [t.join() for t in checks]
listed = sum(len(p.get("Contents", [])) for p in client(PORTS[1]).get_paginator("list_objects_v2").paginate(Bucket=bucket))
print(f"{len(done)} acknowledged writes, {errors} refused attempts, {listed} listed, {len(bad)} lost or wrong")
for b in bad[:5]:
    print("  ", *b)
sys.exit(bool(bad) or listed < len(done))
