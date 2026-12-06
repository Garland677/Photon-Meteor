// ignore: unused_import
import 'package:intl/intl.dart' as intl;

import 'app_localizations.dart';

// ignore_for_file: type=lint

/// The translations for English (`en`).
class AppLocalizationsEn extends AppLocalizations {
  AppLocalizationsEn([String locale = 'en']) : super(locale);

  @override
  String get appTitle => 'Photon Meteor';

  @override
  String get appSubtitle => 'Forward Physical-Spectral Photo Grading';

  @override
  String get engineStatus => 'Spectral GPU Engine';

  @override
  String get engineVersionLabel => 'Core Version';

  @override
  String get gpuBackendLabel => 'GPU Compute Probe';

  @override
  String get themeModeLabel => 'Theme';

  @override
  String get themeLight => 'Light';

  @override
  String get themeDark => 'Dark';

  @override
  String get languageLabel => 'Language';

  @override
  String get languageSystem => 'System';

  @override
  String get languageChinese => '中文';

  @override
  String get languageEnglish => 'English';

  @override
  String get shareInboxTitle => 'Incoming Shared Media';

  @override
  String get shareInboxEmpty =>
      'No external shared files received yet. On Android, share photos/RAW directly from another app to Photon Meteor.';

  @override
  String get refreshProbe => 'Re-probe GPU';

  @override
  String get openFileBtn => 'Photos';

  @override
  String get openSampleRiceBtn => 'Ref';

  @override
  String get backHome => 'Home';

  @override
  String get undo => 'Undo';

  @override
  String get redo => 'Redo';

  @override
  String get filmPresets => 'Film';

  @override
  String get settings => 'Settings';

  @override
  String get exportBtn => 'Export';

  @override
  String get confirmEdit => 'Confirm';

  @override
  String get sbsCompare => 'Side by Side';

  @override
  String get sbsOriginalLabel => 'Original';

  @override
  String get sbsPreviewLabel => 'Preview';

  @override
  String get tabInput => 'Restore';

  @override
  String get tabLayers => 'Imaging';

  @override
  String get tabPrint => 'Projection';

  @override
  String get resetSectionRestore => 'Reset Restore';

  @override
  String get resetSectionImaging => 'Reset Imaging';

  @override
  String get resetSectionProjection => 'Reset Projection';

  @override
  String get resetConfirmHint => 'Tap again to confirm';

  @override
  String get inputMeteringMode => 'Exposure Metering';

  @override
  String get modeInputManual => 'Original';

  @override
  String get exposureEv => 'Light Intensity (EV)';

  @override
  String get wbTemperature => 'Temperature';

  @override
  String get wbTint => 'Tint';

  @override
  String get highlights => 'Highlights';

  @override
  String get shadows => 'Shadows';

  @override
  String get lumaCurve => 'Luminance Curve';

  @override
  String get totalSourceCoverage => 'Total Source Coverage';

  @override
  String get lightTopHint => 'Light enters from top to bottom';

  @override
  String get addChromogenicLayer => '+ Chromogenic';

  @override
  String get addFilterLayer => '+ Filter';

  @override
  String get chromogenicLayer => 'Chromogenic Layer';

  @override
  String get filterLayer => 'Filter Layer';

  @override
  String get layerVisible => 'Toggle Visibility';

  @override
  String get layerRename => 'Rename';

  @override
  String get renameLayerHint => 'Layer name';

  @override
  String get layerDuplicate => 'Duplicate';

  @override
  String get layerDelete => 'Delete';

  @override
  String get layerMoveUp => 'Move Up';

  @override
  String get layerMoveDown => 'Move Down';

  @override
  String get originalPreviewBadge => 'Original';

  @override
  String get sourceWavelengths => 'Source Wavelengths (W)';

  @override
  String get addWavelength => '+ Wavelength';

  @override
  String get wavelengthNm => 'Wavelength (nm)';

  @override
  String get toleranceNm => 'Tolerance (nm)';

  @override
  String get softness => 'Softness';

  @override
  String get strayLightTolerance => 'Stray Light Tolerance';

  @override
  String get strayLightPermeability => 'Stray Light Permeability';

  @override
  String get strayRangeHint =>
      'Amber bottom marker shows active stray-light bands';

  @override
  String get eyedropper => 'Eyedropper';

  @override
  String get eyedropperHint =>
      'Showing incident light arriving at this layer; tap or drag to sample wavelength W';

  @override
  String get absorption => 'Absorption';

  @override
  String get inhibitionTolerance => 'Inhibition Tolerance';

  @override
  String get inhibitionSelf => 'Self Inhibition';

  @override
  String get inhibitionAdjacent => 'Adjacent Inhibition';

  @override
  String get inhibitionCross => 'Cross Inhibition';

  @override
  String get vDirStrength => 'Chroma Inhibition';

  @override
  String get vDirTolerance => 'Chroma Tolerance';

  @override
  String get curveA => 'Curve A (Intensity)';

  @override
  String get curveB => 'Curve B (Output Color)';

  @override
  String get curveAShort => 'A';

  @override
  String get curveBShort => 'B';

  @override
  String get outputSoftness => 'Output Wavelength Softness';

  @override
  String get gain => 'Gain';

  @override
  String get filterCurve => 'Filter Absorption Curve';

  @override
  String get scattering => 'Scattering';

  @override
  String get reflection => 'Reflection';

  @override
  String get autoExposureMode => 'Auto Exposure Calibration';

  @override
  String get modeFollowRestore => 'Follow Restore';

  @override
  String get modeVirtualGreyCard => 'Mid-Grey Perceptual';

  @override
  String get modeSceneAverage => 'Average Metering';

  @override
  String get printExposureEv => 'Projection Exposure (EV)';

  @override
  String get dynamicRangeStops => 'Dynamic Range (EV)';

  @override
  String get resolutionScale => 'Resolution';

  @override
  String get sensorSize => 'Sensor Size';

  @override
  String get cropAndSensor => 'Crop';

  @override
  String get rotateLeft90 => 'Rotate Left 90°';

  @override
  String get rotateRight90 => 'Rotate Right 90°';

  @override
  String get orientationLabel => 'Orientation';

  @override
  String get cropRotation => 'Rotation';

  @override
  String get cropFree => 'Free';

  @override
  String get cropOriginal => 'Original';

  @override
  String get cropReset => 'Reset';

  @override
  String get cropApply => 'Apply';

  @override
  String get cropCancel => 'Cancel';

  @override
  String get sensorOffsetX => 'Offset X';

  @override
  String get sensorOffsetY => 'Offset Y';

  @override
  String get distortionStrength => 'Distortion Correction';

  @override
  String get distortionDetected => 'Embedded profile detected';

  @override
  String get distortionNone => 'No embedded profile';

  @override
  String get outputColorSpace => 'Output Color Space';

  @override
  String get curveConfirm => 'Confirm';

  @override
  String get curveCancel => 'Cancel';

  @override
  String get curveReset => 'Reset';

  @override
  String get presetNaturalName => 'Natural';

  @override
  String get presetHighContrastFilmName => 'Film';

  @override
  String get filmModalTitle => 'Packaged Lightplates';

  @override
  String get presetNameHint => 'Lightplate name';

  @override
  String get saveCurrentAsPreset => 'Save & Export .pm';

  @override
  String get importPmFile => 'Import .pm';

  @override
  String get applyPreset => 'Apply';

  @override
  String get noPresets => 'No packaged lightplates yet.';

  @override
  String get renamePreset => 'Rename';

  @override
  String get deleteConfirmHint => 'Tap again to delete';

  @override
  String get builtinPresetTag => 'Built-in';

  @override
  String get exportPendingTip => 'Export complete';

  @override
  String get libraryEmptyTitle => 'No photos imported yet';

  @override
  String get libraryEmptySubtitle =>
      'Import RAW/JPG/PNG photos without creating copies. Deleting here only removes edit records.';

  @override
  String get selectMode => 'Select';

  @override
  String get cancelSelect => 'Back';

  @override
  String get invertSelection => 'Invert';

  @override
  String selectedCount(int count) {
    return '$count selected';
  }

  @override
  String get copyEdits => 'Copy';

  @override
  String get pasteEdits => 'Paste';

  @override
  String get applyFilm => 'Lightplate';

  @override
  String get deleteEdits => 'Delete';

  @override
  String get copiedEditsToast =>
      'Edits copied. Select target photos and tap Paste';

  @override
  String get sourcePhotoBadge => 'Source';

  @override
  String get copySectionsTitle => 'Select Sections to Copy';

  @override
  String get pasteSectionsTitle => 'Select Sections to Paste';

  @override
  String get originalMissingTitle => 'Original File Missing';

  @override
  String originalMissingBody(String path) {
    return 'The original photo cannot be found or read, so it cannot be opened:\n$path';
  }

  @override
  String get okBtn => 'OK';

  @override
  String get exportDialogTitle => 'Export Photos';

  @override
  String get exportFormatLabel => 'Format';

  @override
  String get exportQualityLabel => 'Quality';

  @override
  String get exportKeepMetadata => 'Preserve Original Metadata (EXIF)';

  @override
  String get exportKeepGps => 'Preserve Location Data (GPS)';

  @override
  String get exportDestination => 'Destination';

  @override
  String get exportChangeFolder => 'Choose Folder';

  @override
  String get exportStart => 'Start Export';

  @override
  String exportingProgress(int done, int total) {
    return 'Exporting $done/$total...';
  }

  @override
  String exportSuccessMsg(int count, String dest) {
    return 'Exported $count photo(s) to $dest';
  }

  @override
  String importedSharedPhotosMsg(int count) {
    return 'Imported $count photos. Select one to start editing';
  }

  @override
  String get previewQualityLabel => 'Preview Quality';

  @override
  String get previewQualityPerformance => 'Performance (540px)';

  @override
  String get previewQualityBalanced => 'Balanced (768px)';

  @override
  String get previewQualityHigh => 'High (1280px)';

  @override
  String get previewQualityUltra => 'Ultra (1920px)';

  @override
  String get previewQualityHint =>
      'Affects preview smoothness only; exports always use full quality';

  @override
  String get finishEditingTitle => 'Finish Editing';

  @override
  String get finishEditingPrompt => 'Save changes before returning home?';

  @override
  String get finishCancel => 'Cancel';

  @override
  String get finishDiscardNo => 'No';

  @override
  String get finishSaveYes => 'Yes';

  @override
  String get temporaryLightplatesTitle => 'Temporary Lightplates';

  @override
  String get packagedLightplatesTitle => 'Packaged Lightplates';

  @override
  String get noTemporaryLightplates =>
      'No temporary lightplates yet. Tap + to snapshot current imaging.';

  @override
  String get presetNameDialogExportTitle => 'Name Packaged Lightplate';

  @override
  String get presetNameDialogImportTitle => 'Name Imported Lightplate';

  @override
  String get presetNameDialogRenameTitle => 'Rename Lightplate';

  @override
  String get presetNameEmptyError => 'Name cannot be empty';

  @override
  String get presetNameDuplicateError =>
      'A packaged lightplate with this name already exists';

  @override
  String presetExportSuccessMsg(String dest) {
    return 'Saved lightplate to $dest';
  }

  @override
  String get pixelBinningLabel => 'Pixel Binning';

  @override
  String get pixelBinningOriginal => 'Orig';

  @override
  String get pixelBinning2x2 => '2×2';

  @override
  String get pixelBinning3x3 => '3×3';

  @override
  String get pixelBinning4x4 => '4×4';

  @override
  String get defaultBinningLabel => 'Default Resolution (Binning)';

  @override
  String get defaultBinningAuto12Mp => 'Auto (2×2 for ≥12MP)';

  @override
  String get defaultBinningHint =>
      'Sets initial Restore binning mode on import; adjustable anytime in Editor';

  @override
  String get spectralInitTitle => 'Full-Spectrum Lightplate Setup';

  @override
  String get spectralInitStyleLabel => 'Style';

  @override
  String get generateLightplateBtn => 'Assemble';

  @override
  String get spectralPointSense => 'Sense';

  @override
  String get spectralPointExclude => 'Exclude';

  @override
  String get spectralExcludeSectionTitle => 'Excluded Bands';

  @override
  String get spectralSenseSectionTitle =>
      'Sense Points (Drag top-down layer order)';

  @override
  String get spectralPointCenterNm => 'Wavelength';

  @override
  String get spectralPointTolerance => 'Tolerance';

  @override
  String get spectralAddHint =>
      'Tap spectrum bar to add · Drag markers to tune wavelength';

  @override
  String get presetOverwriteBtn => 'Overwrite';

  @override
  String get presetNameOverwriteHint =>
      'A lightplate with this name exists; tapping Overwrite will replace it';

  @override
  String get presetNameBuiltinConflictError =>
      'Cannot overwrite a built-in lightplate';

  @override
  String get windowsLightplateDirLabel => 'Lightplate Save Folder';

  @override
  String get windowsLightplateDirReset => 'Reset Default';
}
