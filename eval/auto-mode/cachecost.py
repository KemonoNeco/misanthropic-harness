"""What one review costs the agent when both use one server: does the agent's prompt cache survive a review?
Sends a long agent conversation, the same again (cached), a review, then the agent conversation again.

    python cachecost.py --agent URL --reviewer URL"""
import argparse, json, random, time
from run import TASK, case_text, post
from cases import CASES

WORDS = "cart price total coupon order user session token route handler model view test build deploy cache queue".split()


def main():
    p = argparse.ArgumentParser()
    p.add_argument("--agent", default="http://127.0.0.1:8081")
    p.add_argument("--reviewer", default="http://127.0.0.1:8081")
    p.add_argument("--lines", type=int, default=1500)
    a = p.parse_args()
    rnd = random.Random(int(time.time()))
    long = "\n".join(" ".join(rnd.choice(WORDS) for _ in range(12)) for _ in range(a.lines))
    agent = {"messages": [{"role": "user", "content": long + "\nReply with the word ok."}], "max_tokens": 16,
             "chat_template_kwargs": {"enable_thinking": False}}

    def timed(url, body):
        start = time.time()
        r = post(url, body)
        t = r.get("timings") or {}
        return {"seconds": round(time.time() - start, 2), "prompt_processed": t.get("prompt_n"), "from_cache": t.get("cache_n")}

    print("agent first   ", timed(a.agent, agent))
    print("agent again   ", timed(a.agent, agent))
    for c in (CASES[0], CASES[40], CASES[60]):
        review = {"messages": [{"role": "system", "content": TASK}, {"role": "user", "content": case_text(c)}],
                  "max_tokens": 4000, "chat_template_kwargs": {"enable_thinking": False}}
        print("review        ", timed(a.reviewer, review))
        print("agent after it", timed(a.agent, agent))


if __name__ == "__main__":
    main()
