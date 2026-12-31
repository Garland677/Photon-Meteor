import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_localizations/flutter_localizations.dart';
import 'package:intl/intl.dart' as intl;

import 'app_localizations_en.dart';
import 'app_localizations_zh.dart';

// ignore_for_file: type=lint

/// Callers can lookup localized strings with an instance of AppLocalizations
/// returned by `AppLocalizations.of(context)`.
///
/// Applications need to include `AppLocalizations.delegate()` in their app's
/// `localizationDelegates` list, and the locales they support in the app's
/// `supportedLocales` list. For example:
///
/// ```dart
/// import 'l10n/app_localizations.dart';
///
/// return MaterialApp(
///   localizationsDelegates: AppLocalizations.localizationsDelegates,
///   supportedLocales: AppLocalizations.supportedLocales,
///   home: MyApplicationHome(),
/// );
/// ```
///
/// ## Update pubspec.yaml
///
/// Please make sure to update your pubspec.yaml to include the following
/// packages:
///
/// ```yaml
/// dependencies:
///   # Internationalization support.
///   flutter_localizations:
///     sdk: flutter
///   intl: any # Use the pinned version from flutter_localizations
///
///   # Rest of dependencies
/// ```
///
/// ## iOS Applications
///
/// iOS applications define key application metadata, including supported
/// locales, in an Info.plist file that is built into the application bundle.
/// To configure the locales supported by your app, you’ll need to edit this
/// file.
///
/// First, open your project’s ios/Runner.xcworkspace Xcode workspace file.
/// Then, in the Project Navigator, open the Info.plist file under the Runner
/// project’s Runner folder.
///
/// Next, select the Information Property List item, select Add Item from the
/// Editor menu, then select Localizations from the pop-up menu.
///
/// Select and expand the newly-created Localizations item then, for each
/// locale your application supports, add a new item and select the locale
/// you wish to add from the pop-up menu in the Value field. This list should
/// be consistent with the languages listed in the AppLocalizations.supportedLocales
/// property.
abstract class AppLocalizations {
  AppLocalizations(String locale)
    : localeName = intl.Intl.canonicalizedLocale(locale.toString());

  final String localeName;

  static AppLocalizations? of(BuildContext context) {
    return Localizations.of<AppLocalizations>(context, AppLocalizations);
  }

  static const LocalizationsDelegate<AppLocalizations> delegate =
      _AppLocalizationsDelegate();

  /// A list of this localizations delegate along with the default localizations
  /// delegates.
  ///
  /// Returns a list of localizations delegates containing this delegate along with
  /// GlobalMaterialLocalizations.delegates.
  ///
  /// Additional delegates can be added by appending to this list in
  /// MaterialApp. This list does not have to be used at all if a custom list
  /// of delegates is preferred or required.
  static const List<LocalizationsDelegate<dynamic>> localizationsDelegates =
      <LocalizationsDelegate<dynamic>>[
        delegate,
        ...GlobalMaterialLocalizations.delegates,
      ];

  /// A list of this localizations delegate's supported locales.
  static const List<Locale> supportedLocales = <Locale>[
    Locale('en'),
    Locale('zh'),
  ];

  /// No description provided for @appTitle.
  ///
  /// In en, this message translates to:
  /// **'Photon Meteor'**
  String get appTitle;

  /// No description provided for @appSubtitle.
  ///
  /// In en, this message translates to:
  /// **'Forward Physical-Spectral Photo Grading'**
  String get appSubtitle;

  /// No description provided for @engineStatus.
  ///
  /// In en, this message translates to:
  /// **'Spectral GPU Engine'**
  String get engineStatus;

  /// No description provided for @engineVersionLabel.
  ///
  /// In en, this message translates to:
  /// **'Core Version'**
  String get engineVersionLabel;

  /// No description provided for @gpuBackendLabel.
  ///
  /// In en, this message translates to:
  /// **'GPU Compute Probe'**
  String get gpuBackendLabel;

  /// No description provided for @themeModeLabel.
  ///
  /// In en, this message translates to:
  /// **'Theme'**
  String get themeModeLabel;

  /// No description provided for @themeLight.
  ///
  /// In en, this message translates to:
  /// **'Light'**
  String get themeLight;

  /// No description provided for @themeDark.
  ///
  /// In en, this message translates to:
  /// **'Dark'**
  String get themeDark;

  /// No description provided for @languageLabel.
  ///
  /// In en, this message translates to:
  /// **'Language'**
  String get languageLabel;

  /// No description provided for @languageSystem.
  ///
  /// In en, this message translates to:
  /// **'System'**
  String get languageSystem;

  /// No description provided for @languageChinese.
  ///
  /// In en, this message translates to:
  /// **'中文'**
  String get languageChinese;

  /// No description provided for @languageEnglish.
  ///
  /// In en, this message translates to:
  /// **'English'**
  String get languageEnglish;

  /// No description provided for @shareInboxTitle.
  ///
  /// In en, this message translates to:
  /// **'Incoming Shared Media'**
  String get shareInboxTitle;

  /// No description provided for @shareInboxEmpty.
  ///
  /// In en, this message translates to:
  /// **'No external shared files received yet. On Android, share photos/RAW directly from another app to Photon Meteor.'**
  String get shareInboxEmpty;

  /// No description provided for @refreshProbe.
  ///
  /// In en, this message translates to:
  /// **'Re-probe GPU'**
  String get refreshProbe;

  /// No description provided for @openFileBtn.
  ///
  /// In en, this message translates to:
  /// **'Photos'**
  String get openFileBtn;

  /// No description provided for @openSampleRiceBtn.
  ///
  /// In en, this message translates to:
  /// **'Ref'**
  String get openSampleRiceBtn;

  /// No description provided for @backHome.
  ///
  /// In en, this message translates to:
  /// **'Home'**
  String get backHome;

  /// No description provided for @undo.
  ///
  /// In en, this message translates to:
  /// **'Undo'**
  String get undo;

  /// No description provided for @redo.
  ///
  /// In en, this message translates to:
  /// **'Redo'**
  String get redo;

  /// No description provided for @filmPresets.
  ///
  /// In en, this message translates to:
  /// **'Film'**
  String get filmPresets;

  /// No description provided for @settings.
  ///
  /// In en, this message translates to:
  /// **'Settings'**
  String get settings;

  /// No description provided for @exportBtn.
  ///
  /// In en, this message translates to:
  /// **'Export'**
  String get exportBtn;

  /// No description provided for @confirmEdit.
  ///
  /// In en, this message translates to:
  /// **'Confirm'**
  String get confirmEdit;

  /// No description provided for @sbsCompare.
  ///
  /// In en, this message translates to:
  /// **'Side by Side'**
  String get sbsCompare;

  /// No description provided for @sbsOriginalLabel.
  ///
  /// In en, this message translates to:
  /// **'Original'**
  String get sbsOriginalLabel;

  /// No description provided for @sbsPreviewLabel.
  ///
  /// In en, this message translates to:
  /// **'Preview'**
  String get sbsPreviewLabel;

  /// No description provided for @tabInput.
  ///
  /// In en, this message translates to:
  /// **'Restore'**
  String get tabInput;

  /// No description provided for @tabLayers.
  ///
  /// In en, this message translates to:
  /// **'Imaging'**
  String get tabLayers;

  /// No description provided for @tabPrint.
  ///
  /// In en, this message translates to:
  /// **'Projection'**
  String get tabPrint;

  /// No description provided for @resetSectionRestore.
  ///
  /// In en, this message translates to:
  /// **'Reset Restore'**
  String get resetSectionRestore;

  /// No description provided for @resetSectionImaging.
  ///
  /// In en, this message translates to:
  /// **'Reset Imaging'**
  String get resetSectionImaging;

  /// No description provided for @resetSectionProjection.
  ///
  /// In en, this message translates to:
  /// **'Reset Projection'**
  String get resetSectionProjection;

  /// No description provided for @resetConfirmHint.
  ///
  /// In en, this message translates to:
  /// **'Tap again to confirm'**
  String get resetConfirmHint;

  /// No description provided for @inputMeteringMode.
  ///
  /// In en, this message translates to:
  /// **'Exposure Metering'**
  String get inputMeteringMode;

  /// No description provided for @modeInputManual.
  ///
  /// In en, this message translates to:
  /// **'Original'**
  String get modeInputManual;

  /// No description provided for @exposureEv.
  ///
  /// In en, this message translates to:
  /// **'Light Intensity (EV)'**
  String get exposureEv;

  /// No description provided for @wbTemperature.
  ///
  /// In en, this message translates to:
  /// **'Temperature'**
  String get wbTemperature;

  /// No description provided for @wbTint.
  ///
  /// In en, this message translates to:
  /// **'Tint'**
  String get wbTint;

  /// No description provided for @highlights.
  ///
  /// In en, this message translates to:
  /// **'Brights'**
  String get highlights;

  /// No description provided for @shadows.
  ///
  /// In en, this message translates to:
  /// **'Darks'**
  String get shadows;

  /// No description provided for @lumaCurve.
  ///
  /// In en, this message translates to:
  /// **'Energy Curve'**
  String get lumaCurve;

  /// No description provided for @totalSourceCoverage.
  ///
  /// In en, this message translates to:
  /// **'Total Source Coverage'**
  String get totalSourceCoverage;

  /// No description provided for @lightTopHint.
  ///
  /// In en, this message translates to:
  /// **'Light enters from top to bottom'**
  String get lightTopHint;

  /// No description provided for @addChromogenicLayer.
  ///
  /// In en, this message translates to:
  /// **'+ Chromogenic'**
  String get addChromogenicLayer;

  /// No description provided for @addFilterLayer.
  ///
  /// In en, this message translates to:
  /// **'+ Filter'**
  String get addFilterLayer;

  /// No description provided for @chromogenicLayer.
  ///
  /// In en, this message translates to:
  /// **'Chromogenic Layer'**
  String get chromogenicLayer;

  /// No description provided for @filterLayer.
  ///
  /// In en, this message translates to:
  /// **'Filter Layer'**
  String get filterLayer;

  /// No description provided for @layerVisible.
  ///
  /// In en, this message translates to:
  /// **'Toggle Visibility'**
  String get layerVisible;

  /// No description provided for @layerRename.
  ///
  /// In en, this message translates to:
  /// **'Rename'**
  String get layerRename;

  /// No description provided for @renameLayerHint.
  ///
  /// In en, this message translates to:
  /// **'Layer name'**
  String get renameLayerHint;

  /// No description provided for @layerDuplicate.
  ///
  /// In en, this message translates to:
  /// **'Duplicate'**
  String get layerDuplicate;

  /// No description provided for @layerDelete.
  ///
  /// In en, this message translates to:
  /// **'Delete'**
  String get layerDelete;

  /// No description provided for @layerMoveUp.
  ///
  /// In en, this message translates to:
  /// **'Move Up'**
  String get layerMoveUp;

  /// No description provided for @layerMoveDown.
  ///
  /// In en, this message translates to:
  /// **'Move Down'**
  String get layerMoveDown;

  /// No description provided for @originalPreviewBadge.
  ///
  /// In en, this message translates to:
  /// **'Original'**
  String get originalPreviewBadge;

  /// No description provided for @sourceWavelengths.
  ///
  /// In en, this message translates to:
  /// **'Source Wavelengths (W)'**
  String get sourceWavelengths;

  /// No description provided for @addWavelength.
  ///
  /// In en, this message translates to:
  /// **'+ Wavelength'**
  String get addWavelength;

  /// No description provided for @wavelengthNm.
  ///
  /// In en, this message translates to:
  /// **'Wavelength (nm)'**
  String get wavelengthNm;

  /// No description provided for @toleranceNm.
  ///
  /// In en, this message translates to:
  /// **'Tolerance (nm)'**
  String get toleranceNm;

  /// No description provided for @softness.
  ///
  /// In en, this message translates to:
  /// **'Softness'**
  String get softness;

  /// No description provided for @strayLightTolerance.
  ///
  /// In en, this message translates to:
  /// **'Stray Light Tolerance'**
  String get strayLightTolerance;

  /// No description provided for @strayLightPermeability.
  ///
  /// In en, this message translates to:
  /// **'Stray Light Permeability'**
  String get strayLightPermeability;

  /// No description provided for @strayRangeHint.
  ///
  /// In en, this message translates to:
  /// **'Amber bottom marker shows active stray-light bands'**
  String get strayRangeHint;

  /// No description provided for @eyedropper.
  ///
  /// In en, this message translates to:
  /// **'Eyedropper'**
  String get eyedropper;

  /// No description provided for @eyedropperHint.
  ///
  /// In en, this message translates to:
  /// **'Showing incident light arriving at this layer; tap or drag to sample wavelength W'**
  String get eyedropperHint;

  /// No description provided for @absorption.
  ///
  /// In en, this message translates to:
  /// **'Absorption'**
  String get absorption;

  /// No description provided for @inhibitionTolerance.
  ///
  /// In en, this message translates to:
  /// **'Inhibition Tolerance'**
  String get inhibitionTolerance;

  /// No description provided for @inhibitionSelf.
  ///
  /// In en, this message translates to:
  /// **'Self Inhibition'**
  String get inhibitionSelf;

  /// No description provided for @inhibitionAdjacent.
  ///
  /// In en, this message translates to:
  /// **'Adjacent Inhibition'**
  String get inhibitionAdjacent;

  /// No description provided for @inhibitionCross.
  ///
  /// In en, this message translates to:
  /// **'Cross Inhibition'**
  String get inhibitionCross;

  /// No description provided for @vDirStrength.
  ///
  /// In en, this message translates to:
  /// **'Chroma Inhibition'**
  String get vDirStrength;

  /// No description provided for @vDirTolerance.
  ///
  /// In en, this message translates to:
  /// **'D-Chroma Tolerance'**
  String get vDirTolerance;

  /// No description provided for @textureActivation.
  ///
  /// In en, this message translates to:
  /// **'Texture Activation'**
  String get textureActivation;

  /// No description provided for @textureControl.
  ///
  /// In en, this message translates to:
  /// **'Texture Control'**
  String get textureControl;

  /// No description provided for @sensitivityCurve.
  ///
  /// In en, this message translates to:
  /// **'Sensitivity Curve'**
  String get sensitivityCurve;

  /// No description provided for @curveA.
  ///
  /// In en, this message translates to:
  /// **'Curve A (Intensity)'**
  String get curveA;

  /// No description provided for @curveB.
  ///
  /// In en, this message translates to:
  /// **'Curve B (Output Color)'**
  String get curveB;

  /// No description provided for @curveAShort.
  ///
  /// In en, this message translates to:
  /// **'A'**
  String get curveAShort;

  /// No description provided for @curveBShort.
  ///
  /// In en, this message translates to:
  /// **'B'**
  String get curveBShort;

  /// No description provided for @outputSoftness.
  ///
  /// In en, this message translates to:
  /// **'Output Wavelength Softness'**
  String get outputSoftness;

  /// No description provided for @gain.
  ///
  /// In en, this message translates to:
  /// **'Gain'**
  String get gain;

  /// No description provided for @filterCurve.
  ///
  /// In en, this message translates to:
  /// **'Color Filter Curve'**
  String get filterCurve;

  /// No description provided for @scattering.
  ///
  /// In en, this message translates to:
  /// **'Scattering'**
  String get scattering;

  /// No description provided for @reflection.
  ///
  /// In en, this message translates to:
  /// **'Reflection'**
  String get reflection;

  /// No description provided for @autoExposureMode.
  ///
  /// In en, this message translates to:
  /// **'Auto Exposure Calibration'**
  String get autoExposureMode;

  /// No description provided for @modeFollowRestore.
  ///
  /// In en, this message translates to:
  /// **'Follow Restore'**
  String get modeFollowRestore;

  /// No description provided for @modeSceneAverage.
  ///
  /// In en, this message translates to:
  /// **'Average Metering'**
  String get modeSceneAverage;

  /// No description provided for @modeLockOriginal.
  ///
  /// In en, this message translates to:
  /// **'Lock Restore'**
  String get modeLockOriginal;

  /// No description provided for @printExposureEv.
  ///
  /// In en, this message translates to:
  /// **'Projection Exposure (EV)'**
  String get printExposureEv;

  /// No description provided for @dynamicRangeStops.
  ///
  /// In en, this message translates to:
  /// **'Dynamic Range (EV)'**
  String get dynamicRangeStops;

  /// No description provided for @resolutionScale.
  ///
  /// In en, this message translates to:
  /// **'Resolution'**
  String get resolutionScale;

  /// No description provided for @sensorSize.
  ///
  /// In en, this message translates to:
  /// **'Sensor Size'**
  String get sensorSize;

  /// No description provided for @cropAndSensor.
  ///
  /// In en, this message translates to:
  /// **'Crop'**
  String get cropAndSensor;

  /// No description provided for @rotateLeft90.
  ///
  /// In en, this message translates to:
  /// **'Rotate Left 90°'**
  String get rotateLeft90;

  /// No description provided for @rotateRight90.
  ///
  /// In en, this message translates to:
  /// **'Rotate Right 90°'**
  String get rotateRight90;

  /// No description provided for @orientationLabel.
  ///
  /// In en, this message translates to:
  /// **'Orientation'**
  String get orientationLabel;

  /// No description provided for @cropRotation.
  ///
  /// In en, this message translates to:
  /// **'Rotation'**
  String get cropRotation;

  /// No description provided for @cropFree.
  ///
  /// In en, this message translates to:
  /// **'Free'**
  String get cropFree;

  /// No description provided for @cropOriginal.
  ///
  /// In en, this message translates to:
  /// **'Original'**
  String get cropOriginal;

  /// No description provided for @cropReset.
  ///
  /// In en, this message translates to:
  /// **'Reset'**
  String get cropReset;

  /// No description provided for @cropApply.
  ///
  /// In en, this message translates to:
  /// **'Apply'**
  String get cropApply;

  /// No description provided for @cropCancel.
  ///
  /// In en, this message translates to:
  /// **'Cancel'**
  String get cropCancel;

  /// No description provided for @sensorOffsetX.
  ///
  /// In en, this message translates to:
  /// **'Offset X'**
  String get sensorOffsetX;

  /// No description provided for @sensorOffsetY.
  ///
  /// In en, this message translates to:
  /// **'Offset Y'**
  String get sensorOffsetY;

  /// No description provided for @distortionStrength.
  ///
  /// In en, this message translates to:
  /// **'Distortion Correction'**
  String get distortionStrength;

  /// No description provided for @distortionDetected.
  ///
  /// In en, this message translates to:
  /// **'Embedded profile detected'**
  String get distortionDetected;

  /// No description provided for @distortionNone.
  ///
  /// In en, this message translates to:
  /// **'No embedded profile'**
  String get distortionNone;

  /// No description provided for @outputColorSpace.
  ///
  /// In en, this message translates to:
  /// **'Output Color Space'**
  String get outputColorSpace;

  /// No description provided for @curveConfirm.
  ///
  /// In en, this message translates to:
  /// **'Confirm'**
  String get curveConfirm;

  /// No description provided for @curveCancel.
  ///
  /// In en, this message translates to:
  /// **'Cancel'**
  String get curveCancel;

  /// No description provided for @curveReset.
  ///
  /// In en, this message translates to:
  /// **'Reset'**
  String get curveReset;

  /// No description provided for @presetNaturalName.
  ///
  /// In en, this message translates to:
  /// **'Natural'**
  String get presetNaturalName;

  /// No description provided for @presetHighContrastFilmName.
  ///
  /// In en, this message translates to:
  /// **'Film'**
  String get presetHighContrastFilmName;

  /// No description provided for @presetTomatoSoupName.
  ///
  /// In en, this message translates to:
  /// **'Tomato soup'**
  String get presetTomatoSoupName;

  /// No description provided for @presetGlassRoomName.
  ///
  /// In en, this message translates to:
  /// **'Glass Room'**
  String get presetGlassRoomName;

  /// No description provided for @presetShyName.
  ///
  /// In en, this message translates to:
  /// **'Shy'**
  String get presetShyName;

  /// No description provided for @presetEveningBreezeName.
  ///
  /// In en, this message translates to:
  /// **'Evening Breeze'**
  String get presetEveningBreezeName;

  /// No description provided for @presetColdWaterName.
  ///
  /// In en, this message translates to:
  /// **'Cold Water'**
  String get presetColdWaterName;

  /// No description provided for @presetGoldLeafName.
  ///
  /// In en, this message translates to:
  /// **'Gold Leaf'**
  String get presetGoldLeafName;

  /// No description provided for @presetIndikaName.
  ///
  /// In en, this message translates to:
  /// **'Indika'**
  String get presetIndikaName;

  /// No description provided for @presetAfterRainName.
  ///
  /// In en, this message translates to:
  /// **'After Rain'**
  String get presetAfterRainName;

  /// No description provided for @presetZeroDegreeName.
  ///
  /// In en, this message translates to:
  /// **'Zero Degree'**
  String get presetZeroDegreeName;

  /// No description provided for @presetCornerName.
  ///
  /// In en, this message translates to:
  /// **'Corner'**
  String get presetCornerName;

  /// No description provided for @presetWhaleName.
  ///
  /// In en, this message translates to:
  /// **'Whale'**
  String get presetWhaleName;

  /// No description provided for @presetVividName.
  ///
  /// In en, this message translates to:
  /// **'Vivid'**
  String get presetVividName;

  /// No description provided for @presetSevereWinterName.
  ///
  /// In en, this message translates to:
  /// **'Severe Winter'**
  String get presetSevereWinterName;

  /// No description provided for @presetAbsintheName.
  ///
  /// In en, this message translates to:
  /// **'Absinthe'**
  String get presetAbsintheName;

  /// No description provided for @presetTraumaName.
  ///
  /// In en, this message translates to:
  /// **'Trauma'**
  String get presetTraumaName;

  /// No description provided for @filmModalTitle.
  ///
  /// In en, this message translates to:
  /// **'Packaged Lightplates'**
  String get filmModalTitle;

  /// No description provided for @presetNameHint.
  ///
  /// In en, this message translates to:
  /// **'Lightplate name'**
  String get presetNameHint;

  /// No description provided for @saveCurrentAsPreset.
  ///
  /// In en, this message translates to:
  /// **'Save & Export .pm'**
  String get saveCurrentAsPreset;

  /// No description provided for @importPmFile.
  ///
  /// In en, this message translates to:
  /// **'Import .pm'**
  String get importPmFile;

  /// No description provided for @applyPreset.
  ///
  /// In en, this message translates to:
  /// **'Apply'**
  String get applyPreset;

  /// No description provided for @noPresets.
  ///
  /// In en, this message translates to:
  /// **'No packaged lightplates yet.'**
  String get noPresets;

  /// No description provided for @renamePreset.
  ///
  /// In en, this message translates to:
  /// **'Rename'**
  String get renamePreset;

  /// No description provided for @deleteConfirmHint.
  ///
  /// In en, this message translates to:
  /// **'Tap again to delete'**
  String get deleteConfirmHint;

  /// No description provided for @builtinPresetTag.
  ///
  /// In en, this message translates to:
  /// **'Built-in'**
  String get builtinPresetTag;

  /// No description provided for @exportPendingTip.
  ///
  /// In en, this message translates to:
  /// **'Export complete'**
  String get exportPendingTip;

  /// No description provided for @libraryEmptyTitle.
  ///
  /// In en, this message translates to:
  /// **'No photos yet'**
  String get libraryEmptyTitle;

  /// No description provided for @libraryEmptySubtitle.
  ///
  /// In en, this message translates to:
  /// **'Import RAW/JPG/PNG photos without creating copies. Deleting here only removes edit records.'**
  String get libraryEmptySubtitle;

  /// No description provided for @selectMode.
  ///
  /// In en, this message translates to:
  /// **'Select'**
  String get selectMode;

  /// No description provided for @cancelSelect.
  ///
  /// In en, this message translates to:
  /// **'Back'**
  String get cancelSelect;

  /// No description provided for @invertSelection.
  ///
  /// In en, this message translates to:
  /// **'Invert'**
  String get invertSelection;

  /// No description provided for @selectedCount.
  ///
  /// In en, this message translates to:
  /// **'{count} selected'**
  String selectedCount(int count);

  /// No description provided for @copyEdits.
  ///
  /// In en, this message translates to:
  /// **'Copy'**
  String get copyEdits;

  /// No description provided for @pasteEdits.
  ///
  /// In en, this message translates to:
  /// **'Paste'**
  String get pasteEdits;

  /// No description provided for @applyFilm.
  ///
  /// In en, this message translates to:
  /// **'Lightplate'**
  String get applyFilm;

  /// No description provided for @deleteEdits.
  ///
  /// In en, this message translates to:
  /// **'Delete'**
  String get deleteEdits;

  /// No description provided for @copiedEditsToast.
  ///
  /// In en, this message translates to:
  /// **'Edits copied. Select target photos and tap Paste'**
  String get copiedEditsToast;

  /// No description provided for @sourcePhotoBadge.
  ///
  /// In en, this message translates to:
  /// **'Source'**
  String get sourcePhotoBadge;

  /// No description provided for @copySectionsTitle.
  ///
  /// In en, this message translates to:
  /// **'Select Sections to Copy'**
  String get copySectionsTitle;

  /// No description provided for @pasteSectionsTitle.
  ///
  /// In en, this message translates to:
  /// **'Select Sections to Paste'**
  String get pasteSectionsTitle;

  /// No description provided for @originalMissingTitle.
  ///
  /// In en, this message translates to:
  /// **'Original File Missing'**
  String get originalMissingTitle;

  /// No description provided for @originalMissingBody.
  ///
  /// In en, this message translates to:
  /// **'The original photo cannot be found or read, so it cannot be opened:\n{path}'**
  String originalMissingBody(String path);

  /// No description provided for @okBtn.
  ///
  /// In en, this message translates to:
  /// **'OK'**
  String get okBtn;

  /// No description provided for @exportDialogTitle.
  ///
  /// In en, this message translates to:
  /// **'Export Photos'**
  String get exportDialogTitle;

  /// No description provided for @exportFormatLabel.
  ///
  /// In en, this message translates to:
  /// **'Format'**
  String get exportFormatLabel;

  /// No description provided for @exportQualityLabel.
  ///
  /// In en, this message translates to:
  /// **'Quality'**
  String get exportQualityLabel;

  /// No description provided for @exportKeepMetadata.
  ///
  /// In en, this message translates to:
  /// **'Preserve Original Metadata (EXIF)'**
  String get exportKeepMetadata;

  /// No description provided for @exportKeepGps.
  ///
  /// In en, this message translates to:
  /// **'Preserve Location Data (GPS)'**
  String get exportKeepGps;

  /// No description provided for @exportDestination.
  ///
  /// In en, this message translates to:
  /// **'Destination'**
  String get exportDestination;

  /// No description provided for @exportChangeFolder.
  ///
  /// In en, this message translates to:
  /// **'Choose Folder'**
  String get exportChangeFolder;

  /// No description provided for @exportStart.
  ///
  /// In en, this message translates to:
  /// **'Start Export'**
  String get exportStart;

  /// No description provided for @exportingProgress.
  ///
  /// In en, this message translates to:
  /// **'Exporting {done}/{total}...'**
  String exportingProgress(int done, int total);

  /// No description provided for @exportSuccessMsg.
  ///
  /// In en, this message translates to:
  /// **'Exported {count} photo(s) to {dest}'**
  String exportSuccessMsg(int count, String dest);

  /// No description provided for @importedSharedPhotosMsg.
  ///
  /// In en, this message translates to:
  /// **'Imported {count} photos. Select one to start editing'**
  String importedSharedPhotosMsg(int count);

  /// No description provided for @previewQualityLabel.
  ///
  /// In en, this message translates to:
  /// **'Preview Quality'**
  String get previewQualityLabel;

  /// No description provided for @previewQualityPerformance.
  ///
  /// In en, this message translates to:
  /// **'Performance (540px)'**
  String get previewQualityPerformance;

  /// No description provided for @previewQualityBalanced.
  ///
  /// In en, this message translates to:
  /// **'Balanced (768px)'**
  String get previewQualityBalanced;

  /// No description provided for @previewQualityHigh.
  ///
  /// In en, this message translates to:
  /// **'High (1280px)'**
  String get previewQualityHigh;

  /// No description provided for @previewQualityUltra.
  ///
  /// In en, this message translates to:
  /// **'Ultra (1920px)'**
  String get previewQualityUltra;

  /// No description provided for @previewQualityHint.
  ///
  /// In en, this message translates to:
  /// **'Affects preview smoothness only; exports always use full quality'**
  String get previewQualityHint;

  /// No description provided for @finishEditingTitle.
  ///
  /// In en, this message translates to:
  /// **'Finish Editing'**
  String get finishEditingTitle;

  /// No description provided for @finishEditingPrompt.
  ///
  /// In en, this message translates to:
  /// **'Save changes before returning home?'**
  String get finishEditingPrompt;

  /// No description provided for @finishCancel.
  ///
  /// In en, this message translates to:
  /// **'Cancel'**
  String get finishCancel;

  /// No description provided for @finishDiscardNo.
  ///
  /// In en, this message translates to:
  /// **'No'**
  String get finishDiscardNo;

  /// No description provided for @finishSaveYes.
  ///
  /// In en, this message translates to:
  /// **'Yes'**
  String get finishSaveYes;

  /// No description provided for @temporaryLightplatesTitle.
  ///
  /// In en, this message translates to:
  /// **'Temporary Lightplates'**
  String get temporaryLightplatesTitle;

  /// No description provided for @packagedLightplatesTitle.
  ///
  /// In en, this message translates to:
  /// **'Packaged Lightplates'**
  String get packagedLightplatesTitle;

  /// No description provided for @noTemporaryLightplates.
  ///
  /// In en, this message translates to:
  /// **'No temporary lightplates yet. Tap + to snapshot current imaging.'**
  String get noTemporaryLightplates;

  /// No description provided for @presetNameDialogExportTitle.
  ///
  /// In en, this message translates to:
  /// **'Name Packaged Lightplate'**
  String get presetNameDialogExportTitle;

  /// No description provided for @presetNameDialogImportTitle.
  ///
  /// In en, this message translates to:
  /// **'Name Imported Lightplate'**
  String get presetNameDialogImportTitle;

  /// No description provided for @presetNameDialogRenameTitle.
  ///
  /// In en, this message translates to:
  /// **'Rename Lightplate'**
  String get presetNameDialogRenameTitle;

  /// No description provided for @presetNameEmptyError.
  ///
  /// In en, this message translates to:
  /// **'Name cannot be empty'**
  String get presetNameEmptyError;

  /// No description provided for @presetNameDuplicateError.
  ///
  /// In en, this message translates to:
  /// **'A packaged lightplate with this name already exists'**
  String get presetNameDuplicateError;

  /// No description provided for @presetExportSuccessMsg.
  ///
  /// In en, this message translates to:
  /// **'Saved lightplate to {dest}'**
  String presetExportSuccessMsg(String dest);

  /// No description provided for @presetExportFileFailedMsg.
  ///
  /// In en, this message translates to:
  /// **'Saved in app, but failed to export lightplate file: {reason}'**
  String presetExportFileFailedMsg(String reason);

  /// No description provided for @pixelBinningLabel.
  ///
  /// In en, this message translates to:
  /// **'Pixel Binning'**
  String get pixelBinningLabel;

  /// No description provided for @pixelBinningOriginal.
  ///
  /// In en, this message translates to:
  /// **'Orig'**
  String get pixelBinningOriginal;

  /// No description provided for @pixelBinning2x2.
  ///
  /// In en, this message translates to:
  /// **'1/4'**
  String get pixelBinning2x2;

  /// No description provided for @pixelBinning3x3.
  ///
  /// In en, this message translates to:
  /// **'1/9'**
  String get pixelBinning3x3;

  /// No description provided for @pixelBinning4x4.
  ///
  /// In en, this message translates to:
  /// **'1/16'**
  String get pixelBinning4x4;

  /// No description provided for @defaultBinningLabel.
  ///
  /// In en, this message translates to:
  /// **'Default Resolution (Binning)'**
  String get defaultBinningLabel;

  /// No description provided for @defaultBinningAuto12Mp.
  ///
  /// In en, this message translates to:
  /// **'Auto (1/4 for >21MP)'**
  String get defaultBinningAuto12Mp;

  /// No description provided for @defaultBinningHint.
  ///
  /// In en, this message translates to:
  /// **'Sets initial Restore binning mode on import; adjustable anytime in Editor'**
  String get defaultBinningHint;

  /// No description provided for @spectralInitTitle.
  ///
  /// In en, this message translates to:
  /// **'Full-Spectrum Lightplate Setup'**
  String get spectralInitTitle;

  /// No description provided for @spectralInitStyleLabel.
  ///
  /// In en, this message translates to:
  /// **'Style'**
  String get spectralInitStyleLabel;

  /// No description provided for @generateLightplateBtn.
  ///
  /// In en, this message translates to:
  /// **'Assemble'**
  String get generateLightplateBtn;

  /// No description provided for @assembleLightplateTitle.
  ///
  /// In en, this message translates to:
  /// **'Assemble Lightplate'**
  String get assembleLightplateTitle;

  /// No description provided for @assembleLightplatePrompt.
  ///
  /// In en, this message translates to:
  /// **'Adjust lightplate details further. You cannot return to the pre-assembly state except by undoing.'**
  String get assembleLightplatePrompt;

  /// No description provided for @clearTemporaryLightplates.
  ///
  /// In en, this message translates to:
  /// **'Clear Temporary Lightplates'**
  String get clearTemporaryLightplates;

  /// No description provided for @clearTemporaryLightplatesConfirmHint.
  ///
  /// In en, this message translates to:
  /// **'Tap again to clear all'**
  String get clearTemporaryLightplatesConfirmHint;

  /// No description provided for @spectralPointSense.
  ///
  /// In en, this message translates to:
  /// **'Sense'**
  String get spectralPointSense;

  /// No description provided for @spectralPointExclude.
  ///
  /// In en, this message translates to:
  /// **'Exclude'**
  String get spectralPointExclude;

  /// No description provided for @spectralExcludeSectionTitle.
  ///
  /// In en, this message translates to:
  /// **'Excluded Bands'**
  String get spectralExcludeSectionTitle;

  /// No description provided for @spectralSenseSectionTitle.
  ///
  /// In en, this message translates to:
  /// **'Sense Points (Drag top-down layer order)'**
  String get spectralSenseSectionTitle;

  /// No description provided for @spectralPointCenterNm.
  ///
  /// In en, this message translates to:
  /// **'Wavelength'**
  String get spectralPointCenterNm;

  /// No description provided for @spectralPointTolerance.
  ///
  /// In en, this message translates to:
  /// **'Tolerance'**
  String get spectralPointTolerance;

  /// No description provided for @spectralAddHint.
  ///
  /// In en, this message translates to:
  /// **'Tap spectrum bar to add · Drag markers to tune wavelength'**
  String get spectralAddHint;

  /// No description provided for @presetOverwriteBtn.
  ///
  /// In en, this message translates to:
  /// **'Overwrite'**
  String get presetOverwriteBtn;

  /// No description provided for @presetNameOverwriteHint.
  ///
  /// In en, this message translates to:
  /// **'A lightplate with this name exists; tapping Overwrite will replace it'**
  String get presetNameOverwriteHint;

  /// No description provided for @presetNameBuiltinConflictError.
  ///
  /// In en, this message translates to:
  /// **'Cannot overwrite a built-in lightplate'**
  String get presetNameBuiltinConflictError;

  /// No description provided for @windowsLightplateDirLabel.
  ///
  /// In en, this message translates to:
  /// **'Export Folder'**
  String get windowsLightplateDirLabel;

  /// No description provided for @windowsLightplateDirReset.
  ///
  /// In en, this message translates to:
  /// **'Reset Default'**
  String get windowsLightplateDirReset;

  /// No description provided for @curveSnapLabel.
  ///
  /// In en, this message translates to:
  /// **'Snap'**
  String get curveSnapLabel;

  /// No description provided for @residualLightBadge.
  ///
  /// In en, this message translates to:
  /// **'Residual · {layerName}'**
  String residualLightBadge(String layerName);

  /// No description provided for @residualBottomBadge.
  ///
  /// In en, this message translates to:
  /// **'Transmitted Residual Light'**
  String get residualBottomBadge;

  /// No description provided for @themeSystem.
  ///
  /// In en, this message translates to:
  /// **'System'**
  String get themeSystem;

  /// No description provided for @selectAll.
  ///
  /// In en, this message translates to:
  /// **'Select All'**
  String get selectAll;

  /// No description provided for @importingTitle.
  ///
  /// In en, this message translates to:
  /// **'Importing'**
  String get importingTitle;

  /// No description provided for @importingProgress.
  ///
  /// In en, this message translates to:
  /// **'Importing {done} / {total}'**
  String importingProgress(int done, int total);

  /// No description provided for @presetPreviewSourceLabel.
  ///
  /// In en, this message translates to:
  /// **'Cover Preview'**
  String get presetPreviewSourceLabel;

  /// No description provided for @presetPreviewReference.
  ///
  /// In en, this message translates to:
  /// **'Reference'**
  String get presetPreviewReference;

  /// No description provided for @presetPreviewCurrentPhoto.
  ///
  /// In en, this message translates to:
  /// **'Current Photo'**
  String get presetPreviewCurrentPhoto;

  /// No description provided for @presetInvalidPngError.
  ///
  /// In en, this message translates to:
  /// **'This PNG image does not contain lightplate data'**
  String get presetInvalidPngError;

  /// No description provided for @exportQueueNotificationTitle.
  ///
  /// In en, this message translates to:
  /// **'Photon Meteor Exporting'**
  String get exportQueueNotificationTitle;

  /// No description provided for @exportQueueNotificationBody.
  ///
  /// In en, this message translates to:
  /// **'{count} remaining to export'**
  String exportQueueNotificationBody(int count);

  /// No description provided for @exportQueuedMsg.
  ///
  /// In en, this message translates to:
  /// **'Queued {count} photo(s) for background export'**
  String exportQueuedMsg(int count);

  /// No description provided for @cameraPermissionDenied.
  ///
  /// In en, this message translates to:
  /// **'Camera permission is required'**
  String get cameraPermissionDenied;

  /// No description provided for @cameraExportSettingsTitle.
  ///
  /// In en, this message translates to:
  /// **'Camera Export Settings'**
  String get cameraExportSettingsTitle;

  /// No description provided for @cameraButtonTooltip.
  ///
  /// In en, this message translates to:
  /// **'Camera'**
  String get cameraButtonTooltip;

  /// No description provided for @versionSelectBtn.
  ///
  /// In en, this message translates to:
  /// **'Select Version'**
  String get versionSelectBtn;

  /// No description provided for @versionSelectTitle.
  ///
  /// In en, this message translates to:
  /// **'Select Version'**
  String get versionSelectTitle;

  /// No description provided for @versionStatusUpToDate.
  ///
  /// In en, this message translates to:
  /// **'Up to date'**
  String get versionStatusUpToDate;

  /// No description provided for @versionStatusUpdateAvailable.
  ///
  /// In en, this message translates to:
  /// **'Update available'**
  String get versionStatusUpdateAvailable;

  /// No description provided for @versionStatusConnectionFailed.
  ///
  /// In en, this message translates to:
  /// **'Unable to connect to GitHub'**
  String get versionStatusConnectionFailed;

  /// No description provided for @versionDownloadBtn.
  ///
  /// In en, this message translates to:
  /// **'Download'**
  String get versionDownloadBtn;

  /// No description provided for @versionCurrentTag.
  ///
  /// In en, this message translates to:
  /// **'Current'**
  String get versionCurrentTag;

  /// No description provided for @versionRetryBtn.
  ///
  /// In en, this message translates to:
  /// **'Retry'**
  String get versionRetryBtn;

  /// No description provided for @versionEmptyList.
  ///
  /// In en, this message translates to:
  /// **'No releases available'**
  String get versionEmptyList;

  /// No description provided for @versionDownloadFailed.
  ///
  /// In en, this message translates to:
  /// **'Download or update failed'**
  String get versionDownloadFailed;

  /// No description provided for @cameraExportPixelsLabel.
  ///
  /// In en, this message translates to:
  /// **'Export Pixels'**
  String get cameraExportPixelsLabel;

  /// No description provided for @cameraExportPixelsNone.
  ///
  /// In en, this message translates to:
  /// **'None'**
  String get cameraExportPixelsNone;

  /// No description provided for @cameraExportPixelsHalf.
  ///
  /// In en, this message translates to:
  /// **'Half'**
  String get cameraExportPixelsHalf;

  /// No description provided for @cameraExportPixelsFull.
  ///
  /// In en, this message translates to:
  /// **'Full'**
  String get cameraExportPixelsFull;

  /// No description provided for @cameraSettingsResetLabel.
  ///
  /// In en, this message translates to:
  /// **'Reset camera settings'**
  String get cameraSettingsResetLabel;

  /// No description provided for @cameraFlashNoHardware.
  ///
  /// In en, this message translates to:
  /// **'Flash is not available on this lens'**
  String get cameraFlashNoHardware;

  /// No description provided for @cameraScreenFillPermTitle.
  ///
  /// In en, this message translates to:
  /// **'System Brightness Permission'**
  String get cameraScreenFillPermTitle;

  /// No description provided for @cameraScreenFillPermBody.
  ///
  /// In en, this message translates to:
  /// **'Front screen fill-light uses the Modify System Settings permission to boost display brightness to maximum while illuminating and restore it automatically afterward. Without it, window-level brightness will still be used.'**
  String get cameraScreenFillPermBody;

  /// No description provided for @cameraScreenFillPermGrant.
  ///
  /// In en, this message translates to:
  /// **'Grant'**
  String get cameraScreenFillPermGrant;

  /// No description provided for @cameraScreenFillPermSkip.
  ///
  /// In en, this message translates to:
  /// **'Skip'**
  String get cameraScreenFillPermSkip;

  /// No description provided for @versionReleaseNotesEmpty.
  ///
  /// In en, this message translates to:
  /// **'No release notes provided'**
  String get versionReleaseNotesEmpty;

  /// No description provided for @versionCancelTooltip.
  ///
  /// In en, this message translates to:
  /// **'Cancel'**
  String get versionCancelTooltip;

  /// No description provided for @versionUpdateSuccessTitle.
  ///
  /// In en, this message translates to:
  /// **'Update Successful'**
  String get versionUpdateSuccessTitle;

  /// No description provided for @versionUpdateSuccessBody.
  ///
  /// In en, this message translates to:
  /// **'Successfully updated to version {version}'**
  String versionUpdateSuccessBody(String version);

  /// No description provided for @versionUpdateFailedTitle.
  ///
  /// In en, this message translates to:
  /// **'Update Failed'**
  String get versionUpdateFailedTitle;

  /// No description provided for @versionUpdateFailedBody.
  ///
  /// In en, this message translates to:
  /// **'Failed to update to version {version}: {reason}'**
  String versionUpdateFailedBody(String version, String reason);

  /// No description provided for @versionUpdateFailedBodyNoReason.
  ///
  /// In en, this message translates to:
  /// **'Failed to update to version {version}. Please try again later.'**
  String versionUpdateFailedBodyNoReason(String version);

  /// No description provided for @doubleExposure.
  ///
  /// In en, this message translates to:
  /// **'Double Exposure'**
  String get doubleExposure;

  /// No description provided for @doubleExposureAssistCamera.
  ///
  /// In en, this message translates to:
  /// **'Double Exposure Assist Camera'**
  String get doubleExposureAssistCamera;

  /// No description provided for @doubleExposurePickSecondary.
  ///
  /// In en, this message translates to:
  /// **'Tap second photo to merge'**
  String get doubleExposurePickSecondary;

  /// No description provided for @doubleExposurePrimaryCurve.
  ///
  /// In en, this message translates to:
  /// **'Primary'**
  String get doubleExposurePrimaryCurve;

  /// No description provided for @doubleExposureSecondaryCurve.
  ///
  /// In en, this message translates to:
  /// **'Secondary'**
  String get doubleExposureSecondaryCurve;

  /// No description provided for @doubleExposureOffsetXY.
  ///
  /// In en, this message translates to:
  /// **'XY Offset'**
  String get doubleExposureOffsetXY;

  /// No description provided for @doubleExposureScaleFeather.
  ///
  /// In en, this message translates to:
  /// **'Scale / Feather'**
  String get doubleExposureScaleFeather;

  /// No description provided for @doubleExposureFlipHint.
  ///
  /// In en, this message translates to:
  /// **'Drag to move · Pinch/Wheel to zoom · Double-tap to flip'**
  String get doubleExposureFlipHint;

  /// No description provided for @doubleExposureMerging.
  ///
  /// In en, this message translates to:
  /// **'Merging double exposure...'**
  String get doubleExposureMerging;

  /// No description provided for @doubleExposureMergeFailed.
  ///
  /// In en, this message translates to:
  /// **'Double exposure merge failed'**
  String get doubleExposureMergeFailed;

  /// No description provided for @doubleExposureRotation.
  ///
  /// In en, this message translates to:
  /// **'Rotation'**
  String get doubleExposureRotation;

  /// No description provided for @rawEngineer.
  ///
  /// In en, this message translates to:
  /// **'Raw Engineer'**
  String get rawEngineer;

  /// No description provided for @rawEngineerGroup.
  ///
  /// In en, this message translates to:
  /// **'Group'**
  String get rawEngineerGroup;

  /// No description provided for @rawEngineerGroupPrefix.
  ///
  /// In en, this message translates to:
  /// **'Group'**
  String get rawEngineerGroupPrefix;

  /// No description provided for @rawEngineerMaxDepthReached.
  ///
  /// In en, this message translates to:
  /// **'Maximum group nesting depth (3 levels) reached'**
  String get rawEngineerMaxDepthReached;

  /// No description provided for @rawEngineerMaxPlatesReached.
  ///
  /// In en, this message translates to:
  /// **'Maximum 50 plates per Raw Engineer project'**
  String get rawEngineerMaxPlatesReached;

  /// No description provided for @rawEngineerDuplicatePlate.
  ///
  /// In en, this message translates to:
  /// **'Duplicate Plate'**
  String get rawEngineerDuplicatePlate;

  /// No description provided for @rawEngineerMissingSource.
  ///
  /// In en, this message translates to:
  /// **'Missing source negative(s); cannot open project'**
  String get rawEngineerMissingSource;

  /// No description provided for @rawEngineerExportConfirmTitle.
  ///
  /// In en, this message translates to:
  /// **'Export Raw Engineer Negative'**
  String get rawEngineerExportConfirmTitle;

  /// No description provided for @rawEngineerExportConfirmBody.
  ///
  /// In en, this message translates to:
  /// **'Export current Raw Engineer stack to PMCamera as a 32-bit float .pmdng negative in the background?'**
  String get rawEngineerExportConfirmBody;

  /// No description provided for @rawEngineerExportQueued.
  ///
  /// In en, this message translates to:
  /// **'Raw Engineer export queued'**
  String get rawEngineerExportQueued;

  /// No description provided for @rawEngineerEnergyCurve.
  ///
  /// In en, this message translates to:
  /// **'Energy Curve'**
  String get rawEngineerEnergyCurve;

  /// No description provided for @rawEngineerGroupFilter.
  ///
  /// In en, this message translates to:
  /// **'Group Filter'**
  String get rawEngineerGroupFilter;

  /// No description provided for @rawEngineerMaskEditor.
  ///
  /// In en, this message translates to:
  /// **'Cutout'**
  String get rawEngineerMaskEditor;

  /// No description provided for @rawEngineerAddMask.
  ///
  /// In en, this message translates to:
  /// **'Add Cutout'**
  String get rawEngineerAddMask;

  /// No description provided for @rawEngineerMaskPrefix.
  ///
  /// In en, this message translates to:
  /// **'Cutout'**
  String get rawEngineerMaskPrefix;

  /// No description provided for @rawEngineerMaskPositive.
  ///
  /// In en, this message translates to:
  /// **'Include (+)'**
  String get rawEngineerMaskPositive;

  /// No description provided for @rawEngineerMaskNegative.
  ///
  /// In en, this message translates to:
  /// **'Exclude (-)'**
  String get rawEngineerMaskNegative;

  /// No description provided for @rawEngineerMaskClearStrokes.
  ///
  /// In en, this message translates to:
  /// **'Clear Strokes'**
  String get rawEngineerMaskClearStrokes;

  /// No description provided for @rawEngineerMaskStrength.
  ///
  /// In en, this message translates to:
  /// **'Blocking Strength'**
  String get rawEngineerMaskStrength;

  /// No description provided for @rawEngineerMaskFeather.
  ///
  /// In en, this message translates to:
  /// **'Feather (In / Out)'**
  String get rawEngineerMaskFeather;

  /// No description provided for @rawEngineerMaskGradient.
  ///
  /// In en, this message translates to:
  /// **'Gradient (Strength / Angle)'**
  String get rawEngineerMaskGradient;

  /// No description provided for @rawEngineerMaskHint.
  ///
  /// In en, this message translates to:
  /// **'Paint strokes on preview to segment cutout'**
  String get rawEngineerMaskHint;

  /// No description provided for @rawEngineerUngroup.
  ///
  /// In en, this message translates to:
  /// **'Ungroup'**
  String get rawEngineerUngroup;

  /// No description provided for @rawEngineerProjectSaved.
  ///
  /// In en, this message translates to:
  /// **'Raw Engineer project saved'**
  String get rawEngineerProjectSaved;

  /// No description provided for @githubStarPrefix.
  ///
  /// In en, this message translates to:
  /// **'If you like Photon Meteor~ please give my '**
  String get githubStarPrefix;

  /// No description provided for @githubStarLinkText.
  ///
  /// In en, this message translates to:
  /// **'GitHub page'**
  String get githubStarLinkText;

  /// No description provided for @githubStarSuffix.
  ///
  /// In en, this message translates to:
  /// **' a star'**
  String get githubStarSuffix;

  /// No description provided for @thumbnailsClearedRebuilding.
  ///
  /// In en, this message translates to:
  /// **'Thumbnails were deleted externally, rebuilding...'**
  String get thumbnailsClearedRebuilding;
}

class _AppLocalizationsDelegate
    extends LocalizationsDelegate<AppLocalizations> {
  const _AppLocalizationsDelegate();

  @override
  Future<AppLocalizations> load(Locale locale) {
    return SynchronousFuture<AppLocalizations>(lookupAppLocalizations(locale));
  }

  @override
  bool isSupported(Locale locale) =>
      <String>['en', 'zh'].contains(locale.languageCode);

  @override
  bool shouldReload(_AppLocalizationsDelegate old) => false;
}

AppLocalizations lookupAppLocalizations(Locale locale) {
  // Lookup logic when only language code is specified.
  switch (locale.languageCode) {
    case 'en':
      return AppLocalizationsEn();
    case 'zh':
      return AppLocalizationsZh();
  }

  throw FlutterError(
    'AppLocalizations.delegate failed to load unsupported locale "$locale". This is likely '
    'an issue with the localizations generation tool. Please file an issue '
    'on GitHub with a reproducible sample app and the gen-l10n configuration '
    'that was used.',
  );
}
