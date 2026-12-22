"""Stands in for Unsloth, PyTorch, TRL, Transformers and Datasets, so that worker.py can run without them."""
import json
import os
import sys
import types


def template(messages, ask):
    last = max([i for i, m in enumerate(messages) if m["role"] == "user"], default=-1)
    out = ""
    for i, m in enumerate(messages):
        think = f"<{m['reasoning_content']}>" if m.get("reasoning_content") and i > last else ""
        calls = "".join(f"({c['function']['name']})" for c in m.get("tool_calls", []) if isinstance(c["function"]["arguments"], dict))
        out += f"[{m['role']}]{think}{m['content']}{calls}|"
    return out + ("[assistant]" if ask else "")


class Tokenizer:
    chat_template, eos_token_id = "yes", 0

    def apply_chat_template(self, messages, tools=None, tokenize=True, add_generation_prompt=False, return_dict=True):
        return {"input_ids": [ord(c) for c in template(messages, add_generation_prompt)]}

    def __call__(self, text):
        return {"input_ids": [ord(c) for c in text]}

    def decode(self, tokens, skip_special_tokens=False):
        return "".join(map(chr, tokens))

    def save_pretrained(self, place):
        pass


class Tensor:
    def __init__(self, v, device=None):
        self.v = v


class Model:
    device, changed = "cpu", False

    def __init__(self, name):
        self.changed = os.path.isdir(name)

    def save_pretrained(self, place):
        os.makedirs(place, exist_ok=True)
        with open(os.path.join(place, "adapter_config.json"), "w") as f:
            f.write("{}")

    def save_pretrained_gguf(self, place, tokenizer, save_method="merged", quantization_method=""):
        os.makedirs(place, exist_ok=True)
        with open(os.path.join(place, f"{save_method}-{quantization_method}.gguf"), "w") as f:
            f.write("x")

    def disable_adapter(self):
        import contextlib

        @contextlib.contextmanager
        def off():
            self.changed = False
            yield
            self.changed = True

        return off()

    def __call__(self, input_ids, labels):
        return types.SimpleNamespace(loss=1.0 if self.changed else 2.0)

    def generate(self, input_ids, attention_mask, max_new_tokens, do_sample):
        return [input_ids.v[0] + [ord(c) for c in ("new" if self.changed else "old")]]


class FastLanguageModel:
    @staticmethod
    def from_pretrained(model_name, **options):
        print("loading", model_name, json.dumps(options))
        if model_name == "too/big":
            raise RuntimeError("CUDA out of memory. Tried to allocate 20 GiB")
        return Model(model_name), Tokenizer()

    @staticmethod
    def get_peft_model(model, **options):
        return model

    @staticmethod
    def for_inference(model):
        pass


class Trainer:
    def __init__(self, model, processing_class, train_dataset, eval_dataset, callbacks, args):
        self.rows, self.report, self.args = train_dataset, callbacks[0], args
        self.state = types.SimpleNamespace(global_step=0, max_steps=args.max_steps)
        with open("rows.json", "w") as f:
            json.dump(train_dataset, f)

    def evaluate(self):
        return {"eval_loss": 3.0 if self.state.global_step == 0 else 1.5}

    def train(self, resume_from_checkpoint=None):
        import time

        if resume_from_checkpoint:
            self.state.global_step = int(resume_from_checkpoint.rsplit("-", 1)[1])
        control = types.SimpleNamespace(should_save=False, should_training_stop=False)
        while self.state.global_step < self.state.max_steps and not control.should_training_stop:
            time.sleep(0.05)
            self.state.global_step += 1
            self.report.on_log(self.args, self.state, control, logs={"loss": 3.0 / self.state.global_step})
            self.report.on_step_end(self.args, self.state, control)
        if control.should_save:
            place = os.path.join(self.args.output_dir, f"checkpoint-{self.state.global_step}")
            os.makedirs(place)
            with open(os.path.join(place, "trainer_state.json"), "w") as f:
                f.write("{}")
        return types.SimpleNamespace(training_loss=0.5)


class NoGrad:
    def __enter__(self):
        pass

    def __exit__(self, *_):
        pass


def module(name, **things):
    sys.modules[name] = types.ModuleType(name)
    vars(sys.modules[name]).update(things)


module(
    "torch",
    tensor=Tensor,
    ones_like=lambda t: t,
    no_grad=NoGrad,
    cuda=types.SimpleNamespace(is_available=lambda: False, empty_cache=lambda: None),
)
module("trl", SFTTrainer=Trainer, SFTConfig=lambda **o: types.SimpleNamespace(**o))
module("transformers", TrainerCallback=object)
module("datasets", Dataset=types.SimpleNamespace(from_dict=lambda d: d))
