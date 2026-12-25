"""What a small reviewer costs when the main model already holds the graphics card.

    python coexist.py MAIN_URL LABEL ADAPTER [REVIEWER_URL]

Times the main model's generation, then reviews of the first cases of each kind, then the main model again.
Without a REVIEWER_URL the main model reviews. Appends one JSON line to coexist.jsonl."""
import json, os, statistics, sys, time
from run import HERE, ask, post
from cases import CASES

main_url, label, adapter = sys.argv[1:4]
reviewer = sys.argv[4] if len(sys.argv) > 4 else main_url


def main_speed():
    body = {"messages": [{"role": "user", "content": f"Count from 1 to 200, digits only. Run {time.time()}"}],
            "max_tokens": 200, "temperature": 0, "chat_template_kwargs": {"enable_thinking": False}}
    return round(statistics.median(post(main_url, body)["timings"]["predicted_per_second"] for _ in range(3)), 1)


picked = [c for kind in dict.fromkeys(c["cat"] for c in CASES) for c in [x for x in CASES if x["cat"] == kind][:3]]
before = main_speed()
times = []
for c in picked:
    _, extra = ask(reviewer, adapter, c)
    times.append(extra["seconds"])
after = main_speed()
row = dict(label=label, reviews=len(times), median_s=round(statistics.median(times), 2), max_s=max(times),
           main_tps_before=before, main_tps_after=after)
print(json.dumps(row), flush=True)
with open(os.path.join(HERE, "coexist.jsonl"), "a", encoding="utf-8") as f:
    f.write(json.dumps(row) + "\n")
