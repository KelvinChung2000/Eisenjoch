import ast
import inspect
from pathlib import Path
from typing import TYPE_CHECKING

import pytest

import eisenjoch
from eisenjoch import InitStrategy, Placer, Router
from eisenjoch import eisenjoch as native

if TYPE_CHECKING:
    from enum import StrEnum


@pytest.mark.parametrize(
    ("python_enum", "rust_names"),
    [
        pytest.param(Placer, native.PLACERS, id="placer"),
        pytest.param(Router, native.ROUTERS, id="router"),
        pytest.param(InitStrategy, native.INIT_STRATEGIES, id="init_strategy"),
    ],
)
def test_python_choices_match_rust(
    python_enum: type[StrEnum], rust_names: list[str]
) -> None:
    assert [member.value for member in python_enum] == rust_names


def test_context_stub_matches_the_extension() -> None:
    stub = Path(eisenjoch.__file__).with_name("eisenjoch.pyi")
    declared = {
        method.name: [arg.arg for arg in (*method.args.args, *method.args.kwonlyargs)]
        for node in ast.parse(stub.read_text()).body
        if isinstance(node, ast.ClassDef) and node.name == "Context"
        for method in node.body
        if isinstance(method, ast.FunctionDef)
        and "property" not in map(ast.unparse, method.decorator_list)
    }
    del declared["__new__"]
    built = {
        name: list(inspect.signature(method).parameters)
        for name, method in inspect.getmembers(eisenjoch.Context, callable)
        if not name.startswith("_")
    }
    assert declared == built
