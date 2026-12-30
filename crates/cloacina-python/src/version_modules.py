"""The modules of one version of a package (CLOACINA-T-1724).

One interpreter runs the tasks of two versions of a package when a run is open
at a change of the version. ``sys.modules`` has one entry for a module name, so
an import inside a task function of the old version found the new version, with
no error. Here each version keeps a table of its own modules, and its modules
have an ``__import__`` of their own that reads this table. Python takes
``__import__`` from the ``__builtins__`` of the module that has the import.

``src/loader.rs`` makes one ``VersionModules`` for each load of a package. The
files of a version stay while its code can run (``src/package_files.rs``), so a
function can import a module that the load did not import (CLOACINA-T-1740).
"""

import builtins
import importlib
import os
import sys
import threading
from importlib.machinery import PathFinder
from importlib.util import module_from_spec, resolve_name


class VersionModules:
    def __init__(self, root, folder):
        # The first part of the name of each module of the package.
        self.root = root
        # The folder ``workflow/`` of the version, and the modules next to the
        # package in it that a function was the first to import.
        self.folder = folder
        self.beside = set()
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
        head = name.partition(".")[0]
        return head == self.root or head in self.beside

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
            try:
                return builtins.__import__(name, globals, locals, fromlist, level)
            except ModuleNotFoundError as error:
                head = full.partition(".")[0]
                if self.modules is None or error.name != head:
                    raise
                if not self.load_beside(head):
                    raise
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
            if name in sys.modules and self.shares(name):
                # ``importlib.import_module`` loaded it before.
                module = importlib.import_module(name)
            else:
                module = self.run(name, parent, child)
            self.modules[name] = module
            return module

    def load_beside(self, name):
        """Loads a module of ``workflow/`` that is not in the package folder.

        ``workflow/`` is on ``sys.path`` only during the load, because other
        packages use ``sys.path`` too. The module is for this version only.
        """
        with self.lock:
            if self.owns(name):
                return True
            if PathFinder.find_spec(name, [self.folder]) is None:
                return False
            self.beside.add(name)
            try:
                self.modules[name] = self.run(name, None, name)
            except BaseException:
                self.beside.discard(name)
                raise
            return True

    def run(self, name, parent, child):
        path = [self.folder] if parent is None else getattr(parent, "__path__", None)
        spec = None if path is None else self.find_spec(name, path)
        if spec is None:
            raise ModuleNotFoundError(f"No module named {name!r}", name=name)
        module = module_from_spec(spec)
        if getattr(module, "__path__", None) is not None:
            module.__path__ = list(module.__path__)
        self.partial[name] = module
        if parent is not None:
            setattr(parent, child, module)
        shared = self.share(name, module)
        try:
            if spec.loader is not None:
                spec.loader.exec_module(module)
        except BaseException:
            if parent is not None:
                vars(parent).pop(child, None)
            if shared and sys.modules.get(name) is module:
                sys.modules.pop(name, None)
            raise
        finally:
            del self.partial[name]
        return module

    def shares(self, name):
        """The name in ``sys.modules`` is of this version."""
        return name.startswith(self.root + ".") and (
            sys.modules.get(self.root) is self.modules[self.root]
        )

    def share(self, name, module):
        """Puts the module into ``sys.modules`` when this version is in service.

        ``pickle`` and ``importlib.import_module`` look for it there.
        """
        modules = sys.modules
        if not name.startswith(self.root + "."):
            return False
        try:
            # No call between the check and the store: Python can change the
            # thread at a call, and another version can load there.
            if modules[self.root] is self.modules[self.root]:
                modules[name] = module
                return True
        except KeyError:
            pass
        return False


def leave(folder, workflow, vendor):
    """Takes the folders of a package out of the import system.

    Gives True when a module of ``vendor`` is in ``sys.modules``. Then the
    vendor folder stays.
    """
    folder, workflow, vendor = str(folder), str(workflow), str(vendor)
    in_use = any(comes_from(module, vendor) for module in list(sys.modules.values()))
    gone = {workflow} if in_use else {workflow, vendor}
    sys.path[:] = [entry for entry in sys.path if entry not in gone]
    for entry in list(sys.path_importer_cache):
        if below(entry, folder) and not (in_use and below(entry, vendor)):
            sys.path_importer_cache.pop(entry, None)
    return in_use


def comes_from(module, folder):
    # The dict of the module, because a module can run code when an attribute
    # is missing.
    names = getattr(module, "__dict__", None) or {}
    places = [names.get("__file__")]
    try:
        places += names.get("__path__") or ()
    except TypeError:
        pass
    return any(isinstance(place, str) and below(place, folder) for place in places)


def below(place, folder):
    return place == folder or place.startswith(folder + os.sep)
