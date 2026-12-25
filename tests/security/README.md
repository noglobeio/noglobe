# Security tests

Attacks on a running server, for a test instance of your own that holds
nothing of value:

```sh
python attack_s3.py http://127.0.0.1:9000 ACCESS_KEY SECRET_KEY
python attack_console.py http://127.0.0.1:9000 ROOT_PASSWORD [TOTP_SECRET]   # needs boto3
```

Each line is one attack; the exit code is 1 if any of them got through.
