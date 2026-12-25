# Does what the `python3` program does with its arguments, in an interpreter of
# its own. `main` leaves the exit status in `sys.exit_status_`.
def main(request):
    import builtins, io, json, os, sys, time, types

    request = json.loads(request)
    args = request["args"]
    sys.exit_status_ = 1

    # The process has other users: change the variables of this interpreter only.
    os.putenv = os.unsetenv = lambda *_: None
    environ = os.environ
    environ._data.clear()
    for name, value in request["env"]:
        environ[name] = value
    environ.setdefault("PIP_TARGET", request["packages"])
    environ.setdefault("PIP_ONLY_BINARY", ":all:")
    # It needs a daemon thread, which this interpreter cannot have.
    environ.setdefault("PIP_PROGRESS_BAR", "off")
    environ.setdefault("PIP_DISABLE_PIP_VERSION_CHECK", "1")

    stdin, stdout, stderr = request["fds"]
    text = dict(encoding="utf-8", closefd=False)
    sys.stdin = sys.__stdin__ = open(stdin, "r", errors="surrogateescape", **text)
    sys.stdout = sys.__stdout__ = open(stdout, "w", errors="surrogateescape", **text)
    sys.stderr = sys.__stderr__ = open(stderr, "w", errors="backslashreplace", buffering=1, **text)
    sys.executable = request["executable"]

    # A single long wait cannot be interrupted from outside.
    wait = time.sleep

    def sleep(seconds):
        end = time.monotonic() + seconds
        wait(min(seconds, 0.1))
        while (left := end - time.monotonic()) > 0:
            wait(min(left, 0.1))

    time.sleep = sleep

    def flush():
        for stream in (sys.stdout, sys.stderr):
            try:
                stream.flush()
            except (OSError, ValueError, AttributeError):
                pass

    def usage(message):
        print(message, file=sys.stderr)
        sys.exit(2)

    def run():
        kind, value, rest = "stdin", None, args
        path = [request["packages"]]
        while rest and rest[0].startswith("-") and rest[0] != "-":
            option, rest = rest[0], rest[1:]
            if option in ("-V", "--version", "-VV"):
                return print("Python", sys.version.split()[0])
            if option in ("-h", "--help"):
                return print("usage: python3 [-c CODE | -m MODULE | FILE | -] [ARG]...")
            # -Bc CODE, -cCODE: the letters before c and m are options too.
            letters = option[1:]
            while letters and letters[0] not in "cmWX":
                if letters[0] not in "bBdEiIOPqRsSuvx":
                    usage(f"Unknown option: -{letters[0]}")
                if letters[0] == "u":
                    sys.stdout.reconfigure(write_through=True)
                letters = letters[1:]
            if not letters:
                continue
            letter, value = letters[0], letters[1:]
            if not value:
                if not rest:
                    usage(f"Argument expected for the -{letter} option")
                value, rest = rest[0], rest[1:]
            if letter in "cm":
                kind = letter
                break
        else:
            if rest:
                kind, value, rest = ("stdin", None, rest[1:]) if rest[0] == "-" else ("file", rest[0], rest[1:])
        sys.path += path
        module = types.ModuleType("__main__")
        module.__builtins__ = builtins
        sys.modules["__main__"] = module
        space = module.__dict__
        if kind == "m":
            sys.argv = ["-m", *rest]
            sys.path.insert(0, os.getcwd())
            if value == "pip" and request["pip"]:
                sys.path.append(request["pip"])
            import runpy

            return runpy._run_module_as_main(value)
        if kind == "c":
            sys.argv = ["-c", *rest]
            sys.path.insert(0, "")
            return exec(compile(value, "<string>", "exec", dont_inherit=True), space)
        if kind == "stdin":
            sys.argv = ["-", *rest] if args else [""]
            sys.path.insert(0, "")
            return exec(compile(sys.stdin.read(), "<stdin>", "exec", dont_inherit=True), space)
        sys.argv = [value, *rest]
        if os.path.isdir(value) or value.endswith((".zip", ".pyz")):
            import runpy

            return runpy.run_path(value, run_name="__main__")
        try:
            with io.open_code(os.path.abspath(value)) as file:
                source = file.read()
        except OSError as error:
            usage(f"python3: can't open file '{value}': [Errno {error.errno}] {error.strerror}")
        sys.path.insert(0, os.path.dirname(os.path.abspath(value)))
        module.__file__ = os.path.abspath(value)
        exec(compile(source, value, "exec", dont_inherit=True), space)

    status = 0
    try:
        run()
        # A script may have closed it.
        if sys.stdout and not sys.stdout.closed:
            sys.stdout.flush()
    except SystemExit as error:
        code = error.code
        if code is not None and not isinstance(code, int):
            flush()
            print(code, file=sys.stderr)
            code = 1
        status = (code or 0) & 255
    except BrokenPipeError:
        # As if ended by SIGPIPE.
        status = 141
    except KeyboardInterrupt:
        status = 130
    except BaseException as error:
        flush()
        import traceback

        # Without the lines of this driver.
        trace = error.__traceback__
        while trace and trace.tb_frame.f_code.co_filename == "<string>" and trace.tb_frame.f_globals.get("main") is main:
            trace = trace.tb_next
        traceback.print_exception(type(error), error, trace)
        status = 1
    flush()
    sys.exit_status_ = status
