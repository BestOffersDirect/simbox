"""Leading --json and invalid-command errors on the Python CLI (issues #237, #238)."""

from __future__ import annotations

import argparse
import json

import pytest

from simbox.cli import build_parser, main
from simbox.cli.app import _apply_root_json, _command_choice_error
from simbox.cli.common import NATIVE_VERBS
from simbox.cli.completion import generate_completion
from simbox.errors import ExitCode


def _parse(argv: list[str]) -> argparse.Namespace:
    parser = build_parser()
    args = parser.parse_args(argv)
    _apply_root_json(args, parser)
    return args


class TestLeadingJson:
    def test_leading_json_reaches_the_subcommand(self) -> None:
        assert _parse(["--json", "status"]).json is True

    def test_leading_json_reaches_a_nested_subcommand(self) -> None:
        assert _parse(["--json", "vm", "list"]).json is True

    def test_trailing_json_still_works_and_default_stays_off(self) -> None:
        assert _parse(["status", "--json"]).json is True
        assert _parse(["status"]).json is False

    @pytest.mark.parametrize(
        ("argv", "command"),
        [
            (["version"], "simbox version"),
            (["completion", "bash"], "simbox completion"),
            # "vm list" supports --json, so naming only "vm" would mislead.
            (["vm", "show", "myvm"], "simbox vm show"),
        ],
    )
    def test_leading_json_names_the_command_that_lacks_json(
        self, argv: list[str], command: str, capsys: pytest.CaptureFixture[str]
    ) -> None:
        assert main(["--json", *argv]) == int(ExitCode.USAGE_ERROR)
        payload = json.loads(capsys.readouterr().out)
        assert payload["type"] == "UsageError"
        assert payload["error"] == f"--json is not supported by '{command}'"

    @pytest.mark.parametrize("argv", [["--json"], ["-v", "--json"]])
    def test_leading_json_without_a_command_is_a_json_usage_error(
        self, argv: list[str], capsys: pytest.CaptureFixture[str]
    ) -> None:
        assert main(argv) == int(ExitCode.USAGE_ERROR)
        payload = json.loads(capsys.readouterr().out)
        assert payload["type"] == "UsageError"
        assert payload["error"] == "--json requires a command"

    @pytest.mark.parametrize("argv", [["--json", "help"], ["--json", "help", "status"]])
    def test_leading_json_before_positional_help_is_a_json_usage_error(
        self, argv: list[str], capsys: pytest.CaptureFixture[str]
    ) -> None:
        assert main(argv) == int(ExitCode.USAGE_ERROR)
        payload = json.loads(capsys.readouterr().out)
        assert payload["type"] == "UsageError"
        assert payload["error"] == "--json is not supported by 'simbox help'"

    @pytest.mark.parametrize("argv", [["--j"], ["--j", "version"], ["--j", "help", "status"]])
    def test_abbreviated_leading_json_is_rejected(
        self, argv: list[str], capsys: pytest.CaptureFixture[str]
    ) -> None:
        with pytest.raises(SystemExit) as exc:
            main(argv)
        assert exc.value.code == int(ExitCode.USAGE_ERROR)
        assert "unrecognized arguments: --j" in capsys.readouterr().err

    def test_double_dash_before_help_skips_the_help_shortcut(
        self, capsys: pytest.CaptureFixture[str]
    ) -> None:
        assert main(["--json", "--", "help"]) == int(ExitCode.USAGE_ERROR)
        error = json.loads(capsys.readouterr().out)["error"]
        assert error.startswith("argument command: invalid choice:")

    def test_positional_help_without_json_still_prints_help(
        self, capsys: pytest.CaptureFixture[str]
    ) -> None:
        assert main(["help", "status"]) == int(ExitCode.OK)
        assert capsys.readouterr().out.startswith("usage: simbox status")

    def test_root_help_documents_the_global_json_flag(self) -> None:
        help_text = build_parser().format_help()
        assert "--json         Output JSON, the same as --json after the command." in help_text
        assert "root_json" not in help_text


class TestInvalidCommand:
    def test_invalid_command_lists_native_verbs(self, capsys: pytest.CaptureFixture[str]) -> None:
        with pytest.raises(SystemExit) as exc:
            main(["nosuch"])
        assert exc.value.code == 2
        err = capsys.readouterr().err
        assert "invalid choice: 'nosuch'" in err
        for verb in NATIVE_VERBS:
            assert verb in err.split("choose from", 1)[1]

    def test_invalid_command_lists_native_verbs_in_json(
        self, capsys: pytest.CaptureFixture[str]
    ) -> None:
        assert main(["nosuch", "--json"]) == int(ExitCode.USAGE_ERROR)
        error = json.loads(capsys.readouterr().out)["error"]
        # CPython before 3.12.8 quotes each choice; later versions do not.
        assert error.replace("'", "").endswith(", ".join(NATIVE_VERBS) + ")")

    def test_native_verb_without_native_frontend_explains_how_to_get_it(
        self, capsys: pytest.CaptureFixture[str]
    ) -> None:
        assert main(["--json", "snap"]) == int(ExitCode.USAGE_ERROR)
        error = json.loads(capsys.readouterr().out)["error"]
        assert "invalid choice" not in error
        assert "simbox-v2" in error

    def test_choice_list_text_inside_an_invalid_verb_is_not_split(
        self, capsys: pytest.CaptureFixture[str]
    ) -> None:
        assert main(["--json", "snap (choose from x)"]) == int(ExitCode.USAGE_ERROR)
        error = json.loads(capsys.readouterr().out)["error"]
        assert "invalid choice: 'snap (choose from x)' (choose from " in error
        assert error.replace("'", "").endswith(", ".join(NATIVE_VERBS) + ")")

    def test_quoted_choice_lists_keep_their_quoting(self) -> None:
        # CPython before 3.12.8 quotes each choice; later versions do not.
        message = "argument command: invalid choice: 'x' (choose from 'setup', 'status')"
        rewritten = _command_choice_error(message)
        assert rewritten.endswith(", ".join(f"'{verb}'" for verb in NATIVE_VERBS) + ")")
        assert rewritten.startswith(
            "argument command: invalid choice: 'x' (choose from 'setup', 'status', "
        )

    def test_other_usage_errors_are_unchanged(self) -> None:
        message = "the following arguments are required: vm_cmd"
        assert _command_choice_error(message) == message

    def test_completion_still_offers_every_native_verb(self) -> None:
        script = generate_completion(build_parser(), "bash")
        for verb in NATIVE_VERBS:
            assert verb in script
