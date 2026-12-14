"""Development repository simulator. Sends one event to loopback only."""
import argparse
import hashlib
import hmac
import json
from pathlib import Path
import time
import tomllib
import http.client

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("project", type=int)
parser.add_argument("commit")
parser.add_argument("run_id", type=int)
parser.add_argument("attempt", type=int)
parser.add_argument("sequence", type=int)
parser.add_argument("result", choices=("success", "failure", "running"))
body = json.dumps(vars(parser.parse_args())).encode()
config = tomllib.loads(Path(__file__).with_name("cadre.toml").read_text())
key = config["services"]["repository"]["webhook_secret"].encode()
timestamp = str(int(time.time()))
signature = hmac.new(key, timestamp.encode() + b"." + body, hashlib.sha256)
client = http.client.HTTPConnection("127.0.0.1", 4107, timeout=5)
client.request("POST", "/hooks/builds", body, {
    "Content-Type": "application/json",
    "X-Webhook-Timestamp": timestamp,
    "X-Webhook-Signature": signature.hexdigest(),
})
response = client.getresponse()
print(response.status, response.read().decode())
raise SystemExit(0 if response.status == 200 else 1)
