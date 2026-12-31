// ignore: unused_import
import 'package:intl/intl.dart' as intl;

import 'app_localizations.dart';

// ignore_for_file: type=lint

/// The translations for Chinese (`zh`).
class AppLocalizationsZh extends AppLocalizations {
  AppLocalizationsZh([String locale = 'zh']) : super(locale);

  @override
  String get appTitle => '光子流星';

  @override
  String get appSubtitle => '仿物理光谱成像照片调色';

  @override
  String get engineStatus => '光谱 GPU 引擎';

  @override
  String get engineVersionLabel => '核心版本';

  @override
  String get gpuBackendLabel => 'GPU 计算探测';

  @override
  String get themeModeLabel => '界面主题';

  @override
  String get themeLight => '明亮';

  @override
  String get themeDark => '暗黑';

  @override
  String get languageLabel => '语言';

  @override
  String get languageSystem => '跟随系统';

  @override
  String get languageChinese => '中文';

  @override
  String get languageEnglish => 'English';

  @override
  String get shareInboxTitle => '外部系统分享接入';

  @override
  String get shareInboxEmpty =>
      '暂未收到外部分享文件。在 Android 上可直接从其他软件分享照片或 RAW 到光子流星开始编辑。';

  @override
  String get refreshProbe => '重新探测 GPU';

  @override
  String get openFileBtn => '照片';

  @override
  String get openSampleRiceBtn => '参考';

  @override
  String get backHome => '主页';

  @override
  String get undo => '撤销';

  @override
  String get redo => '重做';

  @override
  String get filmPresets => '光片';

  @override
  String get settings => '设置';

  @override
  String get exportBtn => '导出';

  @override
  String get confirmEdit => '确认编辑';

  @override
  String get sbsCompare => '并排对比';

  @override
  String get sbsOriginalLabel => '原图';

  @override
  String get sbsPreviewLabel => '预览';

  @override
  String get tabInput => '还原';

  @override
  String get tabLayers => '成像';

  @override
  String get tabPrint => '投影';

  @override
  String get resetSectionRestore => '重置还原';

  @override
  String get resetSectionImaging => '重置成像';

  @override
  String get resetSectionProjection => '重置投影';

  @override
  String get resetConfirmHint => '再次点击确认重置';

  @override
  String get inputMeteringMode => '光强测光';

  @override
  String get modeInputManual => '原始光强';

  @override
  String get exposureEv => '光强 (EV)';

  @override
  String get wbTemperature => '色温';

  @override
  String get wbTint => '色调';

  @override
  String get highlights => '亮部';

  @override
  String get shadows => '暗部';

  @override
  String get lumaCurve => '能量曲线';

  @override
  String get totalSourceCoverage => '总来源波长覆盖';

  @override
  String get lightTopHint => '光线自上方进入，逐层穿透';

  @override
  String get addChromogenicLayer => '+ 显色层';

  @override
  String get addFilterLayer => '+ 滤镜层';

  @override
  String get chromogenicLayer => '显色层';

  @override
  String get filterLayer => '滤镜层';

  @override
  String get layerVisible => '显示/隐藏';

  @override
  String get layerRename => '重命名';

  @override
  String get renameLayerHint => '输入层名称';

  @override
  String get layerDuplicate => '复制层';

  @override
  String get layerDelete => '删除层';

  @override
  String get layerMoveUp => '上移层';

  @override
  String get layerMoveDown => '下移层';

  @override
  String get originalPreviewBadge => '原图';

  @override
  String get sourceWavelengths => '来源波长 (W)';

  @override
  String get addWavelength => '+ 添加波长';

  @override
  String get wavelengthNm => '中心波长 (nm)';

  @override
  String get toleranceNm => '波长容差 (nm)';

  @override
  String get softness => '柔和度';

  @override
  String get strayLightTolerance => '杂光容差';

  @override
  String get strayLightPermeability => '杂光透性';

  @override
  String get strayRangeHint => '底部琥珀标线为当前杂光判定波段';

  @override
  String get eyedropper => '吸管取色';

  @override
  String get eyedropperHint => '当前显示到达本层的上层入射光，点击或拖动取色反推波长 W';

  @override
  String get absorption => '吸收率';

  @override
  String get inhibitionTolerance => '抑制容差';

  @override
  String get inhibitionSelf => '本层抑制';

  @override
  String get inhibitionAdjacent => '邻层抑制';

  @override
  String get inhibitionCross => '跨层抑制';

  @override
  String get vDirStrength => '显色抑制';

  @override
  String get vDirTolerance => 'D显色容差';

  @override
  String get textureActivation => '纹理激活';

  @override
  String get textureControl => '纹理控制';

  @override
  String get sensitivityCurve => '感光曲线';

  @override
  String get curveA => '曲线 A（光强输出）';

  @override
  String get curveB => '曲线 B（输出颜色）';

  @override
  String get curveAShort => 'A';

  @override
  String get curveBShort => 'B';

  @override
  String get outputSoftness => '输出波长柔性';

  @override
  String get gain => '增益';

  @override
  String get filterCurve => '滤色曲线';

  @override
  String get scattering => '散射';

  @override
  String get reflection => '反射';

  @override
  String get autoExposureMode => '自动曝光标定';

  @override
  String get modeFollowRestore => '沿用还原';

  @override
  String get modeSceneAverage => '平均测光';

  @override
  String get modeLockOriginal => '锁定还原';

  @override
  String get printExposureEv => '投影曝光 (EV)';

  @override
  String get dynamicRangeStops => '宽容度 (档位)';

  @override
  String get resolutionScale => '分辨率';

  @override
  String get sensorSize => '传感器尺寸';

  @override
  String get cropAndSensor => '裁切';

  @override
  String get rotateLeft90 => '左旋 90°';

  @override
  String get rotateRight90 => '右旋 90°';

  @override
  String get orientationLabel => '方向旋转';

  @override
  String get cropRotation => '旋转角度';

  @override
  String get cropFree => '自由';

  @override
  String get cropOriginal => '原比例';

  @override
  String get cropReset => '重置';

  @override
  String get cropApply => '应用';

  @override
  String get cropCancel => '取消';

  @override
  String get sensorOffsetX => '视口偏移 X';

  @override
  String get sensorOffsetY => '视口偏移 Y';

  @override
  String get distortionStrength => '畸变矫正强度';

  @override
  String get distortionDetected => '已识别内嵌畸变数据';

  @override
  String get distortionNone => '未检测到内嵌畸变';

  @override
  String get outputColorSpace => '输出色彩空间';

  @override
  String get curveConfirm => '确认';

  @override
  String get curveCancel => '取消';

  @override
  String get curveReset => '重置';

  @override
  String get presetNaturalName => '自然';

  @override
  String get presetHighContrastFilmName => '胶片';

  @override
  String get presetTomatoSoupName => '番茄汤';

  @override
  String get presetGlassRoomName => '玻璃房';

  @override
  String get presetShyName => '害羞';

  @override
  String get presetEveningBreezeName => '傍晚的风';

  @override
  String get presetColdWaterName => '冷水';

  @override
  String get presetGoldLeafName => '金箔';

  @override
  String get presetIndikaName => '印蒂卡';

  @override
  String get presetAfterRainName => '雨后';

  @override
  String get presetZeroDegreeName => '零度';

  @override
  String get presetCornerName => '角落';

  @override
  String get presetWhaleName => '鲸';

  @override
  String get presetVividName => '鲜活';

  @override
  String get presetSevereWinterName => '严冬';

  @override
  String get presetAbsintheName => '苦艾酒';

  @override
  String get presetTraumaName => '创伤';

  @override
  String get filmModalTitle => '封装光片';

  @override
  String get presetNameHint => '输入预设名称';

  @override
  String get saveCurrentAsPreset => '导出并保存 .pm';

  @override
  String get importPmFile => '导入 .pm';

  @override
  String get applyPreset => '应用';

  @override
  String get noPresets => '暂无封装光片。';

  @override
  String get renamePreset => '重命名';

  @override
  String get deleteConfirmHint => '再次点击确认删除';

  @override
  String get builtinPresetTag => '内置';

  @override
  String get exportPendingTip => '导出完成';

  @override
  String get libraryEmptyTitle => '暂无照片';

  @override
  String get libraryEmptySubtitle => '导入照片不会产生原图副本；在此删除仅删除编辑记录，绝不影响原图。';

  @override
  String get selectMode => '多选';

  @override
  String get cancelSelect => '返回';

  @override
  String get invertSelection => '反选';

  @override
  String selectedCount(int count) {
    return '已选 $count 项';
  }

  @override
  String get copyEdits => '复制编辑';

  @override
  String get pasteEdits => '粘贴编辑';

  @override
  String get applyFilm => '应用光片';

  @override
  String get deleteEdits => '删除编辑';

  @override
  String get copiedEditsToast => '已复制编辑，请选择目标照片并点击粘贴';

  @override
  String get sourcePhotoBadge => '复制源';

  @override
  String get copySectionsTitle => '选择要复制的分区';

  @override
  String get pasteSectionsTitle => '选择要粘贴的分区';

  @override
  String get originalMissingTitle => '原图文件丢失';

  @override
  String originalMissingBody(String path) {
    return '找不到或无法读取原图文件，已拒绝打开：\n$path';
  }

  @override
  String get okBtn => '确定';

  @override
  String get exportDialogTitle => '导出照片';

  @override
  String get exportFormatLabel => '导出格式';

  @override
  String get exportQualityLabel => '图像质量';

  @override
  String get exportKeepMetadata => '保留原数据 (EXIF)';

  @override
  String get exportKeepGps => '保留地理信息 (GPS)';

  @override
  String get exportDestination => '导出位置';

  @override
  String get exportChangeFolder => '自选目录';

  @override
  String get exportStart => '开始导出';

  @override
  String exportingProgress(int done, int total) {
    return '正在导出 $done/$total...';
  }

  @override
  String exportSuccessMsg(int count, String dest) {
    return '已成功导出 $count 张照片到 $dest';
  }

  @override
  String importedSharedPhotosMsg(int count) {
    return '已导入 $count 张照片，请选择一张开始编辑';
  }

  @override
  String get previewQualityLabel => '预览质量';

  @override
  String get previewQualityPerformance => '极速 (540px)';

  @override
  String get previewQualityBalanced => '均衡 (768px)';

  @override
  String get previewQualityHigh => '高清 (1280px)';

  @override
  String get previewQualityUltra => '超清 (1920px)';

  @override
  String get previewQualityHint => '仅影响编辑预览分辨率与流畅度，不影响导出画质';

  @override
  String get finishEditingTitle => '结束编辑';

  @override
  String get finishEditingPrompt => '是否保存当前编辑？';

  @override
  String get finishCancel => '取消';

  @override
  String get finishDiscardNo => '否';

  @override
  String get finishSaveYes => '是';

  @override
  String get temporaryLightplatesTitle => '临时光片';

  @override
  String get packagedLightplatesTitle => '封装光片';

  @override
  String get noTemporaryLightplates => '暂无临时光片，点击右上角 + 暂存当前成像。';

  @override
  String get presetNameDialogExportTitle => '命名封装光片';

  @override
  String get presetNameDialogImportTitle => '命名导入光片';

  @override
  String get presetNameDialogRenameTitle => '重命名光片';

  @override
  String get presetNameEmptyError => '名称不能为空';

  @override
  String get presetNameDuplicateError => '该封装光片名称已存在，请更换名称';

  @override
  String presetExportSuccessMsg(String dest) {
    return '已保存光片到 $dest';
  }

  @override
  String presetExportFileFailedMsg(String reason) {
    return '已保存至软件内，但导出光片文件失败：$reason';
  }

  @override
  String get pixelBinningLabel => '像素合并';

  @override
  String get pixelBinningOriginal => '原始';

  @override
  String get pixelBinning2x2 => '1/4';

  @override
  String get pixelBinning3x3 => '1/9';

  @override
  String get pixelBinning4x4 => '1/16';

  @override
  String get defaultBinningLabel => '默认分辨率 (像素合并)';

  @override
  String get defaultBinningAuto12Mp => '自动 (>2100 万像素默认 1/4)';

  @override
  String get defaultBinningHint => '设置新导入照片的初始还原像素合并倍率，编辑时可随时更改';

  @override
  String get spectralInitTitle => '全光谱自适应初始化';

  @override
  String get spectralInitStyleLabel => '风格';

  @override
  String get generateLightplateBtn => '拼装';

  @override
  String get assembleLightplateTitle => '拼装光片';

  @override
  String get assembleLightplatePrompt => '进一步调整光片细节，除撤销外无法返回拼装前的状态。';

  @override
  String get clearTemporaryLightplates => '清空临时光片';

  @override
  String get clearTemporaryLightplatesConfirmHint => '再次点击确认清空';

  @override
  String get spectralPointSense => '感色点';

  @override
  String get spectralPointExclude => '排斥点';

  @override
  String get spectralExcludeSectionTitle => '排斥波段';

  @override
  String get spectralSenseSectionTitle => '感色点排序（上→下渗透顺序）';

  @override
  String get spectralPointCenterNm => '波长';

  @override
  String get spectralPointTolerance => '容差';

  @override
  String get spectralAddHint => '点击色带添加点 · 拖动标记调整波长';

  @override
  String get presetOverwriteBtn => '覆盖';

  @override
  String get presetNameOverwriteHint => '已存在同名封装光片，点击覆盖将替换应用内原光片';

  @override
  String get presetNameBuiltinConflictError => '不能与内置光片重名';

  @override
  String get windowsLightplateDirLabel => '导出位置';

  @override
  String get windowsLightplateDirReset => '恢复默认';

  @override
  String get curveSnapLabel => '吸附';

  @override
  String residualLightBadge(String layerName) {
    return '余光 · $layerName';
  }

  @override
  String get residualBottomBadge => '穿透全部层余光';

  @override
  String get themeSystem => '系统';

  @override
  String get selectAll => '全选';

  @override
  String get importingTitle => '正在导入';

  @override
  String importingProgress(int done, int total) {
    return '正在导入 $done / $total';
  }

  @override
  String get presetPreviewSourceLabel => '封面预览图';

  @override
  String get presetPreviewReference => '参考图';

  @override
  String get presetPreviewCurrentPhoto => '当前图片';

  @override
  String get presetInvalidPngError => '该 PNG 图片不包含光片数据';

  @override
  String get exportQueueNotificationTitle => '光子流星正在导出';

  @override
  String exportQueueNotificationBody(int count) {
    return '剩余 $count 张待导出';
  }

  @override
  String exportQueuedMsg(int count) {
    return '已加入后台导出队列（$count 张）';
  }

  @override
  String get cameraPermissionDenied => '需要相机权限才能使用拍摄功能';

  @override
  String get cameraExportSettingsTitle => '相机导出设置';

  @override
  String get cameraButtonTooltip => '相机';

  @override
  String get versionSelectBtn => '选择版本';

  @override
  String get versionSelectTitle => '选择版本';

  @override
  String get versionStatusUpToDate => '已是最新版';

  @override
  String get versionStatusUpdateAvailable => '可以更新';

  @override
  String get versionStatusConnectionFailed => '无法连接至Github';

  @override
  String get versionDownloadBtn => '下载';

  @override
  String get versionCurrentTag => '当前';

  @override
  String get versionRetryBtn => '重试';

  @override
  String get versionEmptyList => '暂无可用版本';

  @override
  String get versionDownloadFailed => '下载或更新失败';

  @override
  String get cameraExportPixelsLabel => '导出像素';

  @override
  String get cameraExportPixelsNone => '无';

  @override
  String get cameraExportPixelsHalf => '半';

  @override
  String get cameraExportPixelsFull => '全';

  @override
  String get cameraSettingsResetLabel => '重置相机设置';

  @override
  String get cameraFlashNoHardware => '当前镜头不支持闪光灯';

  @override
  String get cameraScreenFillPermTitle => '需要修改系统设置权限';

  @override
  String get cameraScreenFillPermBody =>
      '前置屏幕补光需要修改系统设置权限，以便在补光时将屏幕亮度拉至最高并在完成后自动恢复。未授权时仍会尽力调高窗口亮度。';

  @override
  String get cameraScreenFillPermGrant => '去授权';

  @override
  String get cameraScreenFillPermSkip => '暂不';

  @override
  String get versionReleaseNotesEmpty => '暂无更新说明';

  @override
  String get versionCancelTooltip => '取消';

  @override
  String get versionUpdateSuccessTitle => '更新成功';

  @override
  String versionUpdateSuccessBody(String version) {
    return '已成功更新至版本 $version';
  }

  @override
  String get versionUpdateFailedTitle => '更新失败';

  @override
  String versionUpdateFailedBody(String version, String reason) {
    return '更新至版本 $version 失败：$reason';
  }

  @override
  String versionUpdateFailedBodyNoReason(String version) {
    return '更新至版本 $version 失败，请稍后重试。';
  }

  @override
  String get doubleExposure => '双重曝光';

  @override
  String get doubleExposureAssistCamera => '双重曝光辅助拍摄';

  @override
  String get doubleExposurePickSecondary => '点击选择要合并的第二张图（副图）';

  @override
  String get doubleExposurePrimaryCurve => '主图';

  @override
  String get doubleExposureSecondaryCurve => '副图';

  @override
  String get doubleExposureOffsetXY => 'XY 偏移';

  @override
  String get doubleExposureScaleFeather => '缩放 / 羽化';

  @override
  String get doubleExposureFlipHint => '拖动移动 · 双指/滚轮缩放 · 双击左右翻转';

  @override
  String get doubleExposureMerging => '正在合并双重曝光底片…';

  @override
  String get doubleExposureMergeFailed => '双重曝光合并失败';

  @override
  String get doubleExposureRotation => '旋转';

  @override
  String get rawEngineer => '底片工程';

  @override
  String get rawEngineerGroup => '成组';

  @override
  String get rawEngineerGroupPrefix => '编组';

  @override
  String get rawEngineerMaxDepthReached => '已达到最大成组嵌套层级（3层）';

  @override
  String get rawEngineerMaxPlatesReached => '每个底片工程最多支持 50 张底片';

  @override
  String get rawEngineerDuplicatePlate => '复制底片';

  @override
  String get rawEngineerMissingSource => '缺少源底片文件，无法打开工程';

  @override
  String get rawEngineerExportConfirmTitle => '导出底片工程';

  @override
  String get rawEngineerExportConfirmBody =>
      '将当前底片工程状态在后台合并导出为 32-bit 浮点 .pmdng 底片至 PMCamera？';

  @override
  String get rawEngineerExportQueued => '底片工程已加入后台导出队列';

  @override
  String get rawEngineerEnergyCurve => '能量曲线';

  @override
  String get rawEngineerGroupFilter => '组滤镜';

  @override
  String get rawEngineerMaskEditor => '镂空';

  @override
  String get rawEngineerAddMask => '新增镂空';

  @override
  String get rawEngineerMaskPrefix => '镂空';

  @override
  String get rawEngineerMaskPositive => '正选 (+)';

  @override
  String get rawEngineerMaskNegative => '反选 (-)';

  @override
  String get rawEngineerMaskClearStrokes => '清除笔迹';

  @override
  String get rawEngineerMaskStrength => '遮光强度';

  @override
  String get rawEngineerMaskFeather => '羽化 (内 / 外)';

  @override
  String get rawEngineerMaskGradient => '渐变 (强度 / 角度)';

  @override
  String get rawEngineerMaskHint => '在预览图上涂抹笔迹以生成交互式镂空';

  @override
  String get rawEngineerUngroup => '解组';

  @override
  String get rawEngineerProjectSaved => '底片工程已保存';

  @override
  String get githubStarPrefix => '如果你喜欢光子流星~请给我的 ';

  @override
  String get githubStarLinkText => 'Github 页面';

  @override
  String get githubStarSuffix => '点一个星星';

  @override
  String get thumbnailsClearedRebuilding => '缩略图已被外部删除，正在重建';
}
