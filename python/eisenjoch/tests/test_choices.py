import pytest
from eisenjoch import InitStrategy, Placer, Router
from eisenjoch import eisenjoch as native


@pytest.mark.parametrize(
    ("python_enum", "rust_names"),
    [
        pytest.param(Placer, native.PLACERS, id="placer"),
        pytest.param(Router, native.ROUTERS, id="router"),
        pytest.param(InitStrategy, native.INIT_STRATEGIES, id="init_strategy"),
    ],
)
def test_python_choices_match_rust(python_enum, rust_names):
    assert [member.value for member in python_enum] == list(rust_names)
