"""Trains, exports and compares models with Unsloth. The harness writes task.json, and runs this in the run's folder
with the Python that Unsloth is installed in.

Written here:  progress.jsonl  numbers as they come      result.json  what came out
               error.txt       a failure in plain words   out/         adapters, models and checkpoints
"""
import gc
import json
import os
import re
import sys
import time

IGNORE = -100
# Tells supervise.py that the work was stopped, not finished.
SAVED = 75
# The attention parts of common models, and of the layers that newer Qwen models have in their place. A model must have
# some of them, not all.
ATTENTION = ["q_proj", "k_proj", "v_proj", "o_proj", "in_proj_qkv", "in_proj_z", "out_proj"]


class Trouble(Exception):
    """Something the user can act on."""


def note(**numbers):
    with open("progress.jsonl", "a", encoding="utf-8") as f:
        f.write(json.dumps(numbers) + "\n")


def read_rows(path):
    if not os.path.exists(path):
        return []
    with open(path, encoding="utf-8") as f:
        return [json.loads(line) for line in f if line.strip()]


# ---- From conversations to tokens ----


def chat_tokenizer(tokenizer):
    """Models that also see pictures come with a processor. Its tokenizer is enough for text, if it knows the format."""
    inner = getattr(tokenizer, "tokenizer", None)
    return inner if inner is not None and getattr(inner, "chat_template", None) else tokenizer


def template(tokenizer, messages, tools, ask):
    """The tokens of a conversation in the model's own format. With `ask`, up to where the model's reply begins."""
    out = tokenizer.apply_chat_template(
        messages, tools=tools or None, tokenize=True, add_generation_prompt=ask, return_dict=True
    )["input_ids"]
    if hasattr(out, "tolist"):
        out = out.tolist()
    return list(out[0]) if out and isinstance(out[0], (list, tuple)) else list(out)


def same_start(a, b):
    n = 0
    for x, y in zip(a, b):
        if x != y:
            break
        n += 1
    return n


def chat_rows(messages, encode):
    """Rows of (tokens, labels) in which only the assistant's own words count.

    `encode(messages, ask)` gives the tokens. Many formats drop the reasoning of earlier turns once the user speaks again.
    Then the conversation so far is no longer the start of the longer one, and the later turns get a row of their own, in
    which only they count. So the model learns from each reply once, and in the form in which it would really give it.
    """
    done, now = [], None
    for i, m in enumerate(messages):
        if m["role"] != "assistant":
            continue
        before, ask, full = encode(messages[:i], False), encode(messages[:i], True), encode(messages[: i + 1], False)
        # The mark that opens a reply may join with its first token, so the shared part can be a little shorter.
        start = same_start(ask, full)
        if start < len(before):
            raise Trouble("This model's chat format changes earlier messages, so its replies can't be told apart.")
        if now is not None and full[: len(now[0])] == now[0]:
            start = max(start, len(now[0]))
            labels = now[1] + [IGNORE] * (start - len(now[0])) + full[start:]
        else:
            if now is not None:
                done.append(now)
            labels = [IGNORE] * start + full[start:]
        now = (full, labels)
    return done + [now] if now is not None else done


def to_rows(examples, tokenizer, most):
    """All rows that fit, and how many tokens the others have."""
    chat, rows, long = chat_tokenizer(tokenizer), [], []
    for e in examples:
        if "text" in e:
            tokens = list(chat(e["text"])["input_ids"])
            if getattr(chat, "eos_token_id", None) is not None:
                tokens.append(chat.eos_token_id)
            # Plain text can be cut anywhere.
            rows += [(p, list(p)) for p in (tokens[i : i + most] for i in range(0, len(tokens), most)) if len(p) > 1]
            continue
        for row in chat_rows(e["messages"], lambda m, ask: template(chat, m, e.get("tools"), ask)):
            if len(row[0]) <= most:
                rows.append(row)
            else:
                long.append(len(row[0]))
    return rows, long


# ---- The model ----


def load(task, name=None):
    """The model to train, or with `name` one that was saved before."""
    from unsloth import FastLanguageModel

    method = task["method"]
    options = {"max_seq_length": task["max_length"]}
    if name is None and method == "gguf":
        options.update(gguf_file=task["gguf_file"], gguf_packed=True, offload_layers="auto")
    elif method == "gguf":
        options.update(offload_layers="auto")
    else:
        # Without the exact name, Unsloth may fetch another copy of the model than the one the user agreed to.
        options.update(
            load_in_4bit=method == "qlora",
            load_in_16bit=method == "lora",
            full_finetuning=method == "full",
            use_exact_model_name=True,
        )
    return FastLanguageModel.from_pretrained(model_name=name or task["model"], **options)


def add_lora(model, task):
    from unsloth import FastLanguageModel

    options = {"target_modules": ATTENTION} if task["method"] == "gguf" else {}
    return FastLanguageModel.get_peft_model(
        model,
        r=task["rank"],
        lora_alpha=task["rank"],
        lora_dropout=0,
        bias="none",
        use_gradient_checkpointing="unsloth",
        random_state=task["seed"],
        **options,
    )


def is_adapter(folder):
    return os.path.exists(os.path.join(folder, "adapter_config.json"))


# ---- Training ----


def train(task):
    # First, since it changes the libraries below.
    from unsloth import FastLanguageModel  # noqa: F401
    import torch
    from datasets import Dataset
    from transformers import TrainerCallback
    from trl import SFTConfig, SFTTrainer

    model, tokenizer = load(task)
    if task["method"] != "full":
        model = add_lora(model, task)

    most = task["max_length"]
    rows, long = to_rows(read_rows(os.path.join(task["data"], "train.jsonl")), tokenizer, most)
    tests, _ = to_rows(read_rows(os.path.join(task["data"], "test.jsonl")), tokenizer, most)
    # Testing is to show a trend, not to take longer than the training.
    tests = tests[:100]
    print(f"{len(rows)} rows to learn from, {len(tests)} to test with, {len(long)} longer than {most} tokens left out")
    if not rows:
        raise Trouble(
            f"No example fits into max_length {most}. The shortest has {min(long)} tokens. Raise max_length, or use "
            "shorter examples." if long else "The dataset holds nothing to learn from."
        )

    def dataset(rows):
        return Dataset.from_dict({"input_ids": [r[0] for r in rows], "labels": [r[1] for r in rows]})

    class Report(TrainerCallback):
        def on_log(self, args, state, control, logs=None, **_):
            kept = {k: v for k, v in (logs or {}).items() if isinstance(v, (int, float))}
            note(step=state.global_step, of=state.max_steps, at=int(time.time() * 1000), **kept)

        def on_step_end(self, args, state, control, **_):
            if os.path.exists("stop"):
                control.should_save = True
                control.should_training_stop = True

    length = {"max_steps": task["steps"]} if task.get("steps") else {"num_train_epochs": task["epochs"]}
    trainer = SFTTrainer(
        model=model,
        processing_class=chat_tokenizer(tokenizer),
        train_dataset=dataset(rows),
        eval_dataset=dataset(tests) if tests else None,
        callbacks=[Report()],
        args=SFTConfig(
            output_dir="out/checkpoints",
            max_length=most,
            packing=False,
            # The rows are tokens with labels already.
            dataset_kwargs={"skip_prepare_dataset": True},
            per_device_train_batch_size=task["batch_size"],
            per_device_eval_batch_size=1,
            gradient_accumulation_steps=task["accumulate"],
            learning_rate=task["learning_rate"],
            warmup_steps=5,
            weight_decay=0.001,
            optim="adamw_8bit",
            logging_steps=1,
            save_strategy="steps",
            save_steps=task["save_steps"],
            save_total_limit=2,
            seed=task["seed"],
            report_to="none",
            **length,
        ),
    )

    kept = last_checkpoint("out/checkpoints")
    first = None
    if kept:
        print(f"going on from {kept}")
        first = (load_json("first.json") or {}).get("eval_loss")
    elif tests:
        first = trainer.evaluate().get("eval_loss")
        save_json("first.json", {"eval_loss": first})
    out = trainer.train(resume_from_checkpoint=kept)
    if os.path.exists("stop"):
        print("stopped after saving a checkpoint")
        sys.exit(SAVED)

    place = "out/model" if task["method"] == "full" else "out/adapter"
    model.save_pretrained(place)
    tokenizer.save_pretrained(place)
    result = {
        "saved": place,
        "steps": trainer.state.global_step,
        "rows": len(rows),
        "left_out_as_too_long": len(long),
        "train_loss": out.training_loss,
    }
    if tests:
        result.update(test_loss_before=first, test_loss_after=trainer.evaluate().get("eval_loss"))
    if torch.cuda.is_available():
        result["peak_graphics_memory_gb"] = round(torch.cuda.max_memory_reserved() / 1e9, 1)
    save_json("result.json", result)


def last_checkpoint(folder):
    if not os.path.isdir(folder):
        return None
    # One that was cut off while it was written has no trainer_state.json, which comes last.
    found = [(int(m[1]), d) for d in os.listdir(folder) if (m := re.fullmatch(r"checkpoint-(\d+)", d))]
    whole = [f for f in found if os.path.exists(os.path.join(folder, f[1], "trainer_state.json"))]
    return os.path.join(folder, max(whole)[1]) if whole else None


def load_json(path):
    if not os.path.exists(path):
        return None
    with open(path, encoding="utf-8") as f:
        return json.load(f)


def save_json(path, value):
    with open(path, "w", encoding="utf-8") as f:
        json.dump(value, f, indent=1, ensure_ascii=False)


# ---- Export ----


def export(task):
    model, tokenizer = load(task, task["from"])
    place, form, size = "out/export", task["format"], task["quantization"]
    if form == "adapter_gguf":
        model.save_pretrained_gguf(place, tokenizer, save_method="lora", quantization_method=size)
    elif form == "merged_gguf":
        model.save_pretrained_gguf(place, tokenizer, quantization_method=size)
    else:
        model.save_pretrained_merged(place, tokenizer, save_method="merged_16bit")
    # Unsloth may put the result next to the folder it was given.
    end = ".safetensors" if form == "merged" else ".gguf"
    files = [os.path.join(d, f) for d, _, names in os.walk("out") for f in names if f.endswith(end)]
    if not files:
        raise Trouble(f"The export ended without an error, but wrote no {end} file.")
    save_json("result.json", {"files": [{"path": os.path.abspath(f), "bytes": os.path.getsize(f)} for f in files]})


# ---- Comparison ----


def measure(model, tokenizer, examples, task):
    """The mean loss on the examples, and the model's own answers to some of them."""
    import torch
    from unsloth import FastLanguageModel

    chat = chat_tokenizer(tokenizer)
    rows, _ = to_rows(examples, tokenizer, task["max_length"])
    total, count = 0.0, 0
    FastLanguageModel.for_inference(model)
    with torch.no_grad():
        for tokens, labels in rows[: task["examples"]]:
            n = sum(l != IGNORE for l in labels[1:])
            if n:
                put = lambda x: torch.tensor([x], device=model.device)  # noqa: E731
                total += float(model(input_ids=put(tokens), labels=put(labels)).loss) * n
                count += n
        answers = []
        for e in [e for e in examples if "messages" in e][: task["answers"]]:
            last = max(i for i, m in enumerate(e["messages"]) if m["role"] == "assistant")
            ask = template(chat, e["messages"][:last], e.get("tools"), True)
            if len(ask) + task["answer_tokens"] > task["max_length"]:
                answers.append("[too long for max_length]")
                continue
            ids = torch.tensor([ask], device=model.device)
            made = model.generate(
                input_ids=ids, attention_mask=torch.ones_like(ids), max_new_tokens=task["answer_tokens"], do_sample=False
            )
            answers.append(chat.decode(made[0][len(ask) :], skip_special_tokens=True))
            note(answers=len(answers))
    return (total / count if count else None), answers


def compare(task):
    from unsloth import FastLanguageModel  # noqa: F401
    import torch

    examples = read_rows(os.path.join(task["data"], "test.jsonl"))
    if not examples:
        raise Trouble("The dataset has no test examples. Make one with a larger test_share.")
    model, tokenizer = load(task, task["from"])
    after = measure(model, tokenizer, examples, task)
    if is_adapter(task["from"]):
        with model.disable_adapter():
            before = measure(model, tokenizer, examples, task)
    else:
        del model
        gc.collect()
        torch.cuda.empty_cache()
        model, tokenizer = load(task)
        before = measure(model, tokenizer, examples, task)
    chats = [e for e in examples if "messages" in e]
    shown = []
    for e, a, b in zip(chats, before[1], after[1]):
        last = max(i for i, m in enumerate(e["messages"]) if m["role"] == "assistant")
        shown.append({"asked": e["messages"][last - 1], "wanted": e["messages"][last], "before": a, "after": b})
    save_json("out/answers.json", shown)
    save_json("result.json", {"test_loss_before": before[0], "test_loss_after": after[0], "answers": "out/answers.json"})


def main():
    task = load_json("task.json")
    os.makedirs("out", exist_ok=True)
    try:
        {"train": train, "export": export, "compare": compare}[task["do"]](task)
    except Exception as e:
        said = str(e)
        if type(e).__name__ == "OutOfMemoryError" or "out of memory" in said.lower():
            said = (
                "The graphics card ran out of memory. In this order, try a smaller max_length, batch_size 1, method "
                "qlora or gguf, or a smaller model. Also close other programs that use the card."
            )
        elif not isinstance(e, Trouble):
            said = f"{type(e).__name__}: {said}"
        with open("error.txt", "w", encoding="utf-8") as f:
            f.write(said[:4000])
        raise


if __name__ == "__main__":
    main()
