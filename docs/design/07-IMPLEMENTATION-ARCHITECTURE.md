# 实现边界

保留 Vite / React / Tauri / Python 及 SQLite 表结构。工作区保留原 IPC；选库命令停在选择，新增 `inspect_data`、`stage_data` 和 `cancel_data_switch`。配置以 `location.json` 记录生效库，与待切换和上一库文件分离。只有候选实际打开后才更新生效路径。

课堂 JSON 增加可选的 `summary_dirty`、`summary_sources`、`summary_created_at` 和 `note_versions`。更新开始前保留有内容的 summary 和原始索引快照，新结果与来源在一次 SQLite 行更新中发布。旧记录不需要批量迁移；既有未存下的 RC2 历史无从重建。

作业共用一次面向课堂的投影，分类和状态按来源笔记键存入 edits。未明确归并的旧 task 可从待核对找到。整课与分段索引不使用视图行号。相同文字或重叠证据归并；冲突留待核对。

回退应用前关闭所有课堂任务并备份 SQLite（含 WAL 的一致快照）及配置。RC2 能读取已有课堂结构，但其旧失效规则不认识新版本历史和统一作业字段。需要完整回退体验时使用升级前备份。不要删除数据库或覆盖媒体。
