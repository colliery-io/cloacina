"""The modules of one version of a package (CLOACINA-T-1724).

One interpreter runs the tasks of two versions of a package when a run is open
at a change of the version. ``sys.modules`` has one entry for a module name, so
an import inside a task function of the old version found the new version, with
no error. Here each version keeps a table of its own modules, and its modules
have an ``__import__`` of their own that reads this table. Python takes
``__import__`` from the ``__builtins__`` of the module that has the import.

``src/loader.rs`` makes one ``VersionModules`` for each load of a package.
"""

import builtins
import importlib
import sys
import threading
from importlib.machinery import PathFinder
from importlib.util import module_from_spec, resolve_name


class VersionModules:
    def __init__(self, root):
        # The first part of the name of each module of the package.
        self.root = root
        # The modules of this version by full name. None during the load: then
        # ``sys.modules`` has this version, and Python does each import.
        self.modules = None
        # A first import after the load: one at a time, so that a module runs
        # one time. ``partial`` has the modules that run now.
        self.lock = threading.RLock()
        self.partial = {}
        # The ``__builtins__`` of the modules. A plain dict, because a call of a
        # builtin through any other mapping is 2 to 3 times slower.
        self.builtins = {}

    def load(self, entry_module):
        """Imports the entry module, and keeps what the import loaded."""
        try:
            at = sys.meta_path.index(PathFinder)
        except ValueError:
            at = len(sys.meta_path)
        sys.meta_path.insert(at, self)
        try:
            importlib.import_module(entry_module)
        finally:
            sys.meta_path.remove(self)
        self.copy_builtins()
        modules = {
            name: module
            for name, module in list(sys.modules.items())
            if self.owns(name) and module is not None
        }
        for module in modules.values():
            # The path of a folder with no ``__init__.py`` follows ``sys.path``,
            # which the next version changes.
            if getattr(module, "__path__", None) is not None:
                module.__path__ = list(module.__path__)
        self.modules = modules

    def owns(self, name):
        return name == self.root or name.startswith(self.root + ".")

    def copy_builtins(self):
        self.builtins.update({**vars(builtins), "__import__": self.import_name})

    def find_spec(self, name, path=None, target=None):
        """The finder of Python, for a module that gets our ``__builtins__``."""
        if not self.owns(name):
            return None
        spec = PathFinder.find_spec(name, path)
        if spec is not None and spec.loader is not None:
            run = spec.loader.exec_module

            def exec_module(module):
                self.copy_builtins()
                module.__dict__["__builtins__"] = self.builtins
                run(module)

            spec.loader.exec_module = exec_module
        return spec

    def import_name(self, name, globals=None, locals=None, fromlist=(), level=0):
        """The ``__import__`` of the modules of this version."""
        full = name
        if level > 0 and globals and globals.get("__package__"):
            full = resolve_name("." * level + name, globals["__package__"])
        if self.modules is None or not self.owns(full):
            return builtins.__import__(name, globals, locals, fromlist, level)
        module = self.get(full)
        if not fromlist:
            # ``import a.b`` gives ``a``.
            head = len(name.partition(".")[0])
            return self.get(full[: len(full) - len(name) + head])
        wanted = [child for child in fromlist if child != "*"]
        if "*" in fromlist:
            wanted += getattr(module, "__all__", ())
        for child in wanted:
            if hasattr(module, child):
                continue
            submodule = f"{full}.{child}"
            try:
                self.get(submodule)
            except ModuleNotFoundError as error:
                if error.name != submodule:
                    raise
                # Python looks in ``sys.modules`` when an attribute is
                # missing. That is another version, so the import ends here.
                raise ImportError(
                    f"cannot import name {child!r} from {full!r}", name=full
                ) from None
        return module

    def get(self, name):
        """The module ``name`` of this version. The first import loads it."""
        module = self.modules.get(name)
        if module is not None:
            return module
        parent_name, _, child = name.rpartition(".")
        if not parent_name:
            raise ModuleNotFoundError(f"No module named {name!r}", name=name)
        with self.lock:
            parent = self.get(parent_name)
            module = self.modules.get(name) or self.partial.get(name)
            if module is not None:
                return module
            if name in sys.modules and self.in_service():
                # ``importlib.import_module`` loaded it before.
                module = importlib.import_module(name)
            else:
                module = self.run(name, parent, child)
            self.modules[name] = module
            return module

    def run(self, name, parent, child):
        path = getattr(parent, "__path__", None)
        spec = None if path is None else self.find_spec(name, path)
        if spec is None:
            raise ModuleNotFoundError(f"No module named {name!r}", name=name)
        module = module_from_spec(spec)
        self.partial[name] = module
        setattr(parent, child, module)
        shared = self.share(name, module)
        try:
            if spec.loader is not None:
                spec.loader.exec_module(module)
        except BaseException:
            vars(parent).pop(child, None)
            if shared and sys.modules.get(name) is module:
                sys.modules.pop(name, None)
            raise
        finally:
            del self.partial[name]
        return module

    def in_service(self):
        return sys.modules.get(self.root) is self.modules[self.root]

    def share(self, name, module):
        """Puts the module into ``sys.modules`` when this version is in service.

        ``pickle`` and ``importlib.import_module`` look for it there.
        """
        modules = sys.modules
        try:
            # No call between the check and the store: Python can change the
            # thread at a call, and another version can load there.
            if modules[self.root] is self.modules[self.root]:
                modules[name] = module
                return True
        except KeyError:
            pass
        return False
