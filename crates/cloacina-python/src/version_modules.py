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

The modules of a version are those of its folder ``workflow/``: the package of
the entry module, and each module next to it (CLOACINA-T-1746). An installed
library with the name of such a module comes first, as on ``sys.path``. An
``import`` in another package does not find them (CLOACINA-T-1753).
"""

import builtins
import importlib
import os
import sys
import threading
from importlib.machinery import PathFinder
from importlib.util import module_from_spec, resolve_name


# The folders ``workflow/`` and the vendor folders of the packages of this
# process. All other entries of ``sys.path`` are of the host.
workflow_folders = set()
vendor_folders = set()
# The modules of the packages that are in ``sys.modules``: the first part of the
# name, and the version that it is of. The loader runs one import of a package
# at a time, so one thread at a time writes here.
in_service = {}


class VersionModules:
    def __init__(self, owner, root, folder, vendor):
        # The package, for all of its versions.
        self.owner = owner
        # The first part of the name of the entry module.
        self.root = root
        # The folder ``workflow/`` of the version, and its vendor folder.
        self.folder = folder
        self.vendor = vendor
        # The first part of the name of each module next to the root.
        self.beside = frozenset()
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

    def load(self, entry_module, earlier_version):
        """Imports the entry module, and keeps what the import loaded.

        ``earlier_version``: another version of the package is in service, and
        its modules stay in ``sys.modules``.
        """
        workflow_folders.add(self.folder)
        vendor_folders.add(self.vendor)
        # On an agent the folders of the other packages stay on ``sys.path``.
        # They come last, so they do not hide a library of a vendor folder.
        others = workflow_folders - {self.folder}
        sys.path[:] = sorted(sys.path, key=others.__contains__)
        self.beside = self.find_beside()
        # False for a package folder that shares its name with a library: a
        # folder with no ``__init__.py`` in a namespace.
        root_is_own = self.is_own(self.root)
        # The decorators run again only when no other version is there.
        heads = {self.root, *self.beside}
        for head, version in in_service.items():
            if version.owner == self.owner or is_module(head, [self.vendor]):
                heads.add(head)
        versions = {head: in_service.pop(head) for head in heads & in_service.keys()}
        replaced = {head: take_out(head) for head in heads}
        try:
            at = sys.meta_path.index(PathFinder)
        except ValueError:
            at = len(sys.meta_path)
        sys.meta_path.insert(at, self)
        try:
            importlib.import_module(entry_module)
        except BaseException:
            self.settle(replaced, versions)
            raise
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
        if earlier_version:
            self.settle(replaced, versions)
        else:
            own = self.beside | {self.root} if root_is_own else self.beside
            self.settle(replaced, versions, own)

    def find_beside(self):
        """The modules in ``workflow/`` that are of this version only."""
        try:
            entries = os.listdir(self.folder)
        except OSError:
            return frozenset()
        names = {entry.partition(".")[0] for entry in entries}
        names -= {self.root, "__pycache__"}
        return frozenset(filter(self.is_own, names))

    def is_own(self, name):
        """The module in ``workflow/`` is of this version only."""
        own = name.isidentifier() and PathFinder.find_spec(name, [self.folder])
        if not own or name in sys.builtin_module_names:
            return False
        packages = workflow_folders | vendor_folders
        module = sys.modules.get(name)
        if module is not None and not any(comes_from(module, f) for f in packages):
            return False
        host = [entry for entry in sys.path if entry not in packages]
        if own.loader is not None:
            return not is_module(name, host)
        # A folder with no ``__init__.py`` comes after each other module, and
        # Python joins it with a folder of the same name.
        return PathFinder.find_spec(name, [*host, self.vendor]) is None

    def settle(self, replaced, versions, serve=None):
        """Gives ``sys.modules`` the modules that it keeps after a load.

        ``replaced`` has the modules that the load took out, by the first part
        of the name, and ``versions`` what ``in_service`` had for them. With
        ``serve``, this version is in service from now on, and ``serve`` has
        the names that are of this version only. With None, the load failed, or
        it was of an earlier version.
        """
        for head, modules in replaced.items():
            if self.owns(head) and head in sys.modules:
                # A vendored library has one version for the process, and the
                # other packages use it: it keeps its name.
                if serve is not None and not is_vendored(head, modules):
                    if head in serve:
                        in_service[head] = self
                    continue
                take_out(head)
            elif head in sys.modules:
                # The load imported the library of its vendor folder.
                continue
            version = versions.get(head)
            if version is not None:
                if serve is not None and version.owner == self.owner:
                    continue
                if is_vendored(head, {}):
                    continue
                in_service[head] = version
            sys.modules.update(modules)

    def owns(self, name):
        head = name.partition(".")[0]
        return head == self.root or head in self.beside

    def copy_builtins(self):
        self.builtins.update({**vars(builtins), "__import__": self.import_name})

    def find_spec(self, name, path=None, target=None):
        """The finder of Python, for a module that gets our ``__builtins__``."""
        if not self.owns(name):
            return None
        if name in self.beside:
            path = [self.folder]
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
            head = full.partition(".")[0]
            if head in in_service and not self.owns(full):
                # ``sys.modules`` has it, but it is of another package, or of
                # another version of this one.
                raise ModuleNotFoundError(f"No module named {head!r}", name=head)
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
        with self.lock:
            parent = self.get(parent_name) if parent_name else None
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
        head, dot, _ = name.partition(".")
        module = self.modules.get(head)
        return bool(dot) and module is not None and sys.modules.get(head) is module

    def share(self, name, module):
        """Puts the module into ``sys.modules`` when this version is in service.

        ``pickle`` and ``importlib.import_module`` look for it there.
        """
        modules = sys.modules
        head, dot, _ = name.partition(".")
        if not dot:
            return False
        try:
            # No call between the check and the store: Python can change the
            # thread at a call, and another version can load there.
            if modules[head] is self.modules[head]:
                modules[name] = module
                return True
        except KeyError:
            pass
        return False


def is_module(name, path):
    """A folder of ``path`` has the module, not only a folder of that name."""
    spec = PathFinder.find_spec(name, path)
    return spec is not None and spec.loader is not None


def is_vendored(name, modules):
    """A package has a vendored library ``name``. ``modules``: those of it that
    ``sys.modules`` had."""
    module = modules.get(name)
    if module is not None and any(comes_from(module, f) for f in vendor_folders):
        return True
    return is_module(name, [e for e in sys.path if e in vendor_folders])


def take_out(head):
    """Takes a module and the modules below it out of ``sys.modules``."""
    names = [n for n in list(sys.modules) if n == head or n.startswith(head + ".")]
    return {name: sys.modules.pop(name) for name in names}


def leave(folder, workflow, vendor):
    """Takes the modules and the folders of a package out of the import system.

    Gives True when a module of ``vendor`` is in ``sys.modules``. Then the
    vendor folder stays.
    """
    folder, workflow, vendor = str(folder), str(workflow), str(vendor)
    for head, version in list(in_service.items()):
        if version.folder == workflow:
            del in_service[head]
    for name, module in list(sys.modules.items()):
        if comes_from(module, workflow):
            sys.modules.pop(name, None)
    workflow_folders.discard(workflow)
    in_use = any(comes_from(module, vendor) for module in list(sys.modules.values()))
    if not in_use:
        vendor_folders.discard(vendor)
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
