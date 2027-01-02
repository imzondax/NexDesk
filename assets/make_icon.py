# NexDesk, ZNDX Software
"""Renders icon.svg and icon-small.svg into nexdesk.ico and icon.png. Needs Pillow and Microsoft Edge."""
import pathlib, subprocess, tempfile
from PIL import Image

HERE = pathlib.Path(__file__).resolve().parent
EDGE = r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe"
SIDE = 960  # A multiple of 16, 20 and 24, so the small icons stay sharp.


def render(name):
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as folder:
        folder = pathlib.Path(folder)
        svg = (HERE / name).read_text(encoding="utf-8")
        page = folder / "icon.html"
        page.write_text(f"<style>body{{margin:0}}svg{{display:block;width:{SIDE}px;height:{SIDE}px}}</style>{svg}", encoding="utf-8")
        shot = folder / "icon.png"
        subprocess.run([EDGE, "--headless", "--disable-gpu", "--force-device-scale-factor=1", f"--user-data-dir={folder / 'edge'}",
                        "--default-background-color=00000000", f"--window-size={SIDE},{SIDE}", f"--screenshot={shot}", page.as_uri()],
                       check=True, capture_output=True, timeout=60)
        return Image.open(shot).convert("RGBA").copy()


large, small = render("icon.svg"), render("icon-small.svg")
sizes = [16, 20, 24, 32, 40, 48, 64, 128, 256]
images = [(small if s <= 24 else large).resize((s, s), Image.LANCZOS) for s in sizes]
images[-1].save(HERE / "icon.png")
images[-1].save(HERE / "nexdesk.ico", sizes=[(s, s) for s in sizes], append_images=images[:-1])
