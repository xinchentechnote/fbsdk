import sys
from pathlib import Path

# 使 ``pytest`` 从仓库根目录也能直接运行：把 python/ 加入 sys.path
sys.path.insert(0, str(Path(__file__).resolve().parent))
