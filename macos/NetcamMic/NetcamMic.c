// netcam mic: a Core Audio "Audio Server Plug-in" that adds an input device
// called "netcam mic" to macOS. Every app (Teams, Zoom, FaceTime, browsers,
// Raneen) can pick it like a USB microphone.
//
// The audio comes from the netcam sender on the network (the Pi's camera mic).
// The Rust core (libnetcam.a, ../../include/netcam.h) does the network part:
// it subscribes to the sender, receives uncompressed RTP audio, smooths network
// jitter with an adaptive buffer and corrects clock drift by resampling. This
// file is only the Core Audio side: one device, one stereo float input stream
// at 48 kHz, and an IO callback that asks the Rust core for each block.
//
// Structure follows Apple's NullAudio sample driver: object IDs 1 (plug-in),
// 2 (device), 3 (input stream), and a zero-timestamp clock running at the
// nominal rate from the host clock.

#include <CoreAudio/AudioServerPlugIn.h>
#include <CoreFoundation/CoreFoundation.h>
#include <mach/mach_time.h>
#include <os/log.h>
#include <pthread.h>
#include <stdatomic.h>
#include <string.h>

#include "netcam.h"

// ---- constants ----

enum {
    kObjectID_PlugIn = kAudioObjectPlugInObject, // 1
    kObjectID_Device = 2,
    kObjectID_Stream = 3,
};

#define kDeviceName "netcam mic"
#define kManufacturer "netcam"
#define kDeviceUID "netcam-mic-device"
#define kModelUID "netcam-mic-model"
#define kSampleRate 48000.0
#define kChannels 2
#define kBytesPerFrame (sizeof(Float32) * kChannels)
#define kZeroTimeStampPeriod 16384
#define kLatencyFloorMs 6

static os_log_t sLog;

// ---- state ----

static AudioServerPlugInHostRef gHost = NULL;
static pthread_mutex_t gStateMutex = PTHREAD_MUTEX_INITIALIZER;
static UInt32 gRefCount = 0;
static UInt64 gIOCount = 0;
static Float64 gHostTicksPerFrame = 0;
static UInt64 gAnchorHostTime = 0;
static UInt64 gNumberTimeStamps = 0;
static netcam_audio *gAudio = NULL;

// ---- interface forward declarations ----

static HRESULT NM_QueryInterface(void *inDriver, REFIID inUUID, LPVOID *outInterface);
static ULONG NM_AddRef(void *inDriver);
static ULONG NM_Release(void *inDriver);
static OSStatus NM_Initialize(AudioServerPlugInDriverRef inDriver, AudioServerPlugInHostRef inHost);
static OSStatus NM_CreateDevice(AudioServerPlugInDriverRef inDriver, CFDictionaryRef inDescription,
                                const AudioServerPlugInClientInfo *inClientInfo, AudioObjectID *outDeviceObjectID);
static OSStatus NM_DestroyDevice(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID);
static OSStatus NM_AddDeviceClient(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID,
                                   const AudioServerPlugInClientInfo *inClientInfo);
static OSStatus NM_RemoveDeviceClient(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID,
                                      const AudioServerPlugInClientInfo *inClientInfo);
static OSStatus NM_PerformDeviceConfigurationChange(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID,
                                                    UInt64 inChangeAction, void *inChangeInfo);
static OSStatus NM_AbortDeviceConfigurationChange(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID,
                                                  UInt64 inChangeAction, void *inChangeInfo);
static Boolean NM_HasProperty(AudioServerPlugInDriverRef inDriver, AudioObjectID inObjectID, pid_t inClientProcessID,
                              const AudioObjectPropertyAddress *inAddress);
static OSStatus NM_IsPropertySettable(AudioServerPlugInDriverRef inDriver, AudioObjectID inObjectID,
                                      pid_t inClientProcessID, const AudioObjectPropertyAddress *inAddress,
                                      Boolean *outIsSettable);
static OSStatus NM_GetPropertyDataSize(AudioServerPlugInDriverRef inDriver, AudioObjectID inObjectID,
                                       pid_t inClientProcessID, const AudioObjectPropertyAddress *inAddress,
                                       UInt32 inQualifierDataSize, const void *inQualifierData, UInt32 *outDataSize);
static OSStatus NM_GetPropertyData(AudioServerPlugInDriverRef inDriver, AudioObjectID inObjectID,
                                   pid_t inClientProcessID, const AudioObjectPropertyAddress *inAddress,
                                   UInt32 inQualifierDataSize, const void *inQualifierData, UInt32 inDataSize,
                                   UInt32 *outDataSize, void *outData);
static OSStatus NM_SetPropertyData(AudioServerPlugInDriverRef inDriver, AudioObjectID inObjectID,
                                   pid_t inClientProcessID, const AudioObjectPropertyAddress *inAddress,
                                   UInt32 inQualifierDataSize, const void *inQualifierData, UInt32 inDataSize,
                                   const void *inData);
static OSStatus NM_StartIO(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID, UInt32 inClientID);
static OSStatus NM_StopIO(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID, UInt32 inClientID);
static OSStatus NM_GetZeroTimeStamp(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID,
                                    UInt32 inClientID, Float64 *outSampleTime, UInt64 *outHostTime, UInt64 *outSeed);
static OSStatus NM_WillDoIOOperation(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID,
                                     UInt32 inClientID, UInt32 inOperationID, Boolean *outWillDo,
                                     Boolean *outWillDoInPlace);
static OSStatus NM_BeginIOOperation(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID,
                                    UInt32 inClientID, UInt32 inOperationID, UInt32 inIOBufferFrameSize,
                                    const AudioServerPlugInIOCycleInfo *inIOCycleInfo);
static OSStatus NM_DoIOOperation(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID,
                                 AudioObjectID inStreamObjectID, UInt32 inClientID, UInt32 inOperationID,
                                 UInt32 inIOBufferFrameSize, const AudioServerPlugInIOCycleInfo *inIOCycleInfo,
                                 void *ioMainBuffer, void *ioSecondaryBuffer);
static OSStatus NM_EndIOOperation(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID,
                                  UInt32 inClientID, UInt32 inOperationID, UInt32 inIOBufferFrameSize,
                                  const AudioServerPlugInIOCycleInfo *inIOCycleInfo);

static AudioServerPlugInDriverInterface gInterface = {
    NULL,
    NM_QueryInterface,
    NM_AddRef,
    NM_Release,
    NM_Initialize,
    NM_CreateDevice,
    NM_DestroyDevice,
    NM_AddDeviceClient,
    NM_RemoveDeviceClient,
    NM_PerformDeviceConfigurationChange,
    NM_AbortDeviceConfigurationChange,
    NM_HasProperty,
    NM_IsPropertySettable,
    NM_GetPropertyDataSize,
    NM_GetPropertyData,
    NM_SetPropertyData,
    NM_StartIO,
    NM_StopIO,
    NM_GetZeroTimeStamp,
    NM_WillDoIOOperation,
    NM_BeginIOOperation,
    NM_DoIOOperation,
    NM_EndIOOperation,
};
static AudioServerPlugInDriverInterface *gInterfacePtr = &gInterface;
static AudioServerPlugInDriverRef gDriverRef = &gInterfacePtr;

// ---- factory (named in Info.plist CFPlugInFactories) ----

void *NetcamMic_Create(CFAllocatorRef inAllocator, CFUUIDRef inRequestedTypeUUID);
void *NetcamMic_Create(CFAllocatorRef inAllocator, CFUUIDRef inRequestedTypeUUID) {
    (void)inAllocator;
    if (CFEqual(inRequestedTypeUUID, kAudioServerPlugInTypeUUID)) {
        return gDriverRef;
    }
    return NULL;
}

// ---- IUnknown ----

static HRESULT NM_QueryInterface(void *inDriver, REFIID inUUID, LPVOID *outInterface) {
    if (inDriver != gDriverRef || outInterface == NULL) return kAudioHardwareBadObjectError;
    CFUUIDRef requested = CFUUIDCreateFromUUIDBytes(NULL, inUUID);
    HRESULT result = E_NOINTERFACE;
    if (CFEqual(requested, IUnknownUUID) || CFEqual(requested, kAudioServerPlugInDriverInterfaceUUID)) {
        pthread_mutex_lock(&gStateMutex);
        gRefCount++;
        pthread_mutex_unlock(&gStateMutex);
        *outInterface = gDriverRef;
        result = S_OK;
    }
    CFRelease(requested);
    return result;
}

static ULONG NM_AddRef(void *inDriver) {
    if (inDriver != gDriverRef) return 0;
    pthread_mutex_lock(&gStateMutex);
    ULONG r = ++gRefCount;
    pthread_mutex_unlock(&gStateMutex);
    return r;
}

static ULONG NM_Release(void *inDriver) {
    if (inDriver != gDriverRef) return 0;
    pthread_mutex_lock(&gStateMutex);
    ULONG r = gRefCount > 0 ? --gRefCount : 0;
    pthread_mutex_unlock(&gStateMutex);
    return r;
}

// ---- basic operations ----

static OSStatus NM_Initialize(AudioServerPlugInDriverRef inDriver, AudioServerPlugInHostRef inHost) {
    if (inDriver != gDriverRef) return kAudioHardwareBadObjectError;
    sLog = os_log_create("netcam.mic", "driver");
    gHost = inHost;
    mach_timebase_info_data_t tb;
    mach_timebase_info(&tb);
    Float64 hostClockFrequency = (Float64)tb.denom / (Float64)tb.numer * 1000000000.0;
    gHostTicksPerFrame = hostClockFrequency / kSampleRate;
    // Start the network side now (cheap while idle: it only subscribes
    // to the sender while an app is recording).
    gAudio = netcam_audio_start(NULL, NULL, (uint32_t)kSampleRate, kLatencyFloorMs);
    if (gAudio == NULL) {
        os_log_error(sLog, "netcam mic: could not start the network receiver (UDP 5002 in use, or no network access)");
    } else {
        os_log(sLog, "netcam mic: loaded, receiver listening on UDP 5002 (netcam %{public}s)", netcam_version());
    }
    return kAudioHardwareNoError;
}

static OSStatus NM_CreateDevice(AudioServerPlugInDriverRef d, CFDictionaryRef desc, const AudioServerPlugInClientInfo *ci,
                                AudioObjectID *out) {
    (void)d; (void)desc; (void)ci; (void)out;
    return kAudioHardwareUnsupportedOperationError;
}
static OSStatus NM_DestroyDevice(AudioServerPlugInDriverRef d, AudioObjectID id) {
    (void)d; (void)id;
    return kAudioHardwareUnsupportedOperationError;
}
static OSStatus NM_AddDeviceClient(AudioServerPlugInDriverRef d, AudioObjectID id, const AudioServerPlugInClientInfo *ci) {
    (void)d; (void)ci;
    return id == kObjectID_Device ? kAudioHardwareNoError : kAudioHardwareBadObjectError;
}
static OSStatus NM_RemoveDeviceClient(AudioServerPlugInDriverRef d, AudioObjectID id, const AudioServerPlugInClientInfo *ci) {
    (void)d; (void)ci;
    return id == kObjectID_Device ? kAudioHardwareNoError : kAudioHardwareBadObjectError;
}
static OSStatus NM_PerformDeviceConfigurationChange(AudioServerPlugInDriverRef d, AudioObjectID id, UInt64 a, void *i) {
    (void)d; (void)id; (void)a; (void)i;
    return kAudioHardwareNoError;
}
static OSStatus NM_AbortDeviceConfigurationChange(AudioServerPlugInDriverRef d, AudioObjectID id, UInt64 a, void *i) {
    (void)d; (void)id; (void)a; (void)i;
    return kAudioHardwareNoError;
}

// ---- property helpers ----

static AudioStreamBasicDescription StreamFormat(void) {
    AudioStreamBasicDescription f;
    memset(&f, 0, sizeof f);
    f.mSampleRate = kSampleRate;
    f.mFormatID = kAudioFormatLinearPCM;
    f.mFormatFlags = kAudioFormatFlagIsFloat | kAudioFormatFlagsNativeEndian | kAudioFormatFlagIsPacked;
    f.mBytesPerPacket = kBytesPerFrame;
    f.mFramesPerPacket = 1;
    f.mBytesPerFrame = kBytesPerFrame;
    f.mChannelsPerFrame = kChannels;
    f.mBitsPerChannel = 32;
    return f;
}

#define RETURN_VALUE(type, value)                                             \
    do {                                                                      \
        if (inDataSize < sizeof(type)) return kAudioHardwareBadPropertySizeError; \
        *(type *)outData = (value);                                           \
        *outDataSize = sizeof(type);                                          \
        return kAudioHardwareNoError;                                         \
    } while (0)

#define RETURN_CFSTRING(cstr) RETURN_VALUE(CFStringRef, CFStringCreateWithCString(NULL, (cstr), kCFStringEncodingUTF8))

static Boolean IsInput(const AudioObjectPropertyAddress *a) {
    return a->mScope == kAudioObjectPropertyScopeInput || a->mScope == kAudioObjectPropertyScopeGlobal;
}

// Log (rate-limited) any property Core Audio asks for that we don't know, as a
// readable four-character code: Core Audio drops a device if a property it
// needs is missing, and its own log hides which one.
static void LogUnknown(const char *what, AudioObjectID obj, const AudioObjectPropertyAddress *a) {
    static _Atomic int logged = 0;
    if (atomic_fetch_add(&logged, 1) >= 200) return;
    UInt32 s = a->mSelector, sc = a->mScope;
    char sel[5] = {(char)(s >> 24), (char)(s >> 16), (char)(s >> 8), (char)s, 0};
    char scope[5] = {(char)(sc >> 24), (char)(sc >> 16), (char)(sc >> 8), (char)sc, 0};
    os_log(sLog, "netcam mic: %{public}s: unknown property '%{public}s' scope '%{public}s' on object %u", what, sel, scope,
           (unsigned)obj);
}

// ---- HasProperty ----

static Boolean NM_HasProperty(AudioServerPlugInDriverRef d, AudioObjectID obj, pid_t pid,
                              const AudioObjectPropertyAddress *a) {
    (void)d; (void)pid;
    switch (obj) {
    case kObjectID_PlugIn:
        switch (a->mSelector) {
        case kAudioObjectPropertyBaseClass:
        case kAudioObjectPropertyClass:
        case kAudioObjectPropertyOwner:
        case kAudioObjectPropertyManufacturer:
        case kAudioObjectPropertyOwnedObjects:
        case kAudioPlugInPropertyDeviceList:
        case kAudioPlugInPropertyTranslateUIDToDevice:
        case kAudioPlugInPropertyResourceBundle:
        case kAudioPlugInPropertyBoxList:
        case kAudioPlugInPropertyTranslateUIDToBox:
        case kAudioPlugInPropertyClockDeviceList:
        case kAudioPlugInPropertyTranslateUIDToClockDevice:
        case kAudioObjectPropertyCustomPropertyInfoList:
            return true;
        }
        return false;
    case kObjectID_Device:
        switch (a->mSelector) {
        case kAudioObjectPropertyBaseClass:
        case kAudioObjectPropertyClass:
        case kAudioObjectPropertyOwner:
        case kAudioObjectPropertyName:
        case kAudioObjectPropertyManufacturer:
        case kAudioObjectPropertyOwnedObjects:
        case kAudioDevicePropertyDeviceUID:
        case kAudioDevicePropertyModelUID:
        case kAudioDevicePropertyTransportType:
        case kAudioDevicePropertyRelatedDevices:
        case kAudioDevicePropertyClockDomain:
        case kAudioDevicePropertyDeviceIsAlive:
        case kAudioDevicePropertyDeviceIsRunning:
        case kAudioObjectPropertyControlList:
        case kAudioDevicePropertyNominalSampleRate:
        case kAudioDevicePropertyAvailableNominalSampleRates:
        case kAudioDevicePropertyIsHidden:
        case kAudioDevicePropertyZeroTimeStampPeriod:
        case kAudioDevicePropertyStreams:
        case kAudioObjectPropertyCustomPropertyInfoList:
            return true;
        // Core Audio asks for these in every scope (input, output, global)
        // and drops the device if any is missing, even on an input-only
        // device; the output-scope answers below say "nothing here".
        case kAudioDevicePropertyDeviceCanBeDefaultDevice:
        case kAudioDevicePropertyDeviceCanBeDefaultSystemDevice:
        case kAudioDevicePropertyLatency:
        case kAudioDevicePropertySafetyOffset:
        case kAudioDevicePropertyPreferredChannelsForStereo:
        case kAudioDevicePropertyPreferredChannelLayout:
            return true;
        }
        return false;
    case kObjectID_Stream:
        switch (a->mSelector) {
        case kAudioObjectPropertyBaseClass:
        case kAudioObjectPropertyClass:
        case kAudioObjectPropertyOwner:
        case kAudioObjectPropertyOwnedObjects:
        case kAudioStreamPropertyIsActive:
        case kAudioStreamPropertyDirection:
        case kAudioStreamPropertyTerminalType:
        case kAudioStreamPropertyStartingChannel:
        case kAudioStreamPropertyLatency:
        case kAudioStreamPropertyVirtualFormat:
        case kAudioStreamPropertyPhysicalFormat:
        case kAudioStreamPropertyAvailableVirtualFormats:
        case kAudioStreamPropertyAvailablePhysicalFormats:
        case kAudioObjectPropertyCustomPropertyInfoList:
            return true;
        }
        return false;
    }
    return false;
}

static OSStatus NM_IsPropertySettable(AudioServerPlugInDriverRef d, AudioObjectID obj, pid_t pid,
                                      const AudioObjectPropertyAddress *a, Boolean *outIsSettable) {
    if (!NM_HasProperty(d, obj, pid, a)) return kAudioHardwareUnknownPropertyError;
    // Only the formats and the rate may be "set", to their one fixed value.
    *outIsSettable = (obj == kObjectID_Stream && (a->mSelector == kAudioStreamPropertyVirtualFormat ||
                                                  a->mSelector == kAudioStreamPropertyPhysicalFormat)) ||
                     (obj == kObjectID_Device && a->mSelector == kAudioDevicePropertyNominalSampleRate);
    return kAudioHardwareNoError;
}

// ---- GetPropertyDataSize ----

static OSStatus NM_GetPropertyDataSize(AudioServerPlugInDriverRef d, AudioObjectID obj, pid_t pid,
                                       const AudioObjectPropertyAddress *a, UInt32 qsize, const void *q,
                                       UInt32 *outDataSize) {
    (void)qsize; (void)q;
    if (!NM_HasProperty(d, obj, pid, a)) {
        LogUnknown("GetPropertyDataSize", obj, a);
        return kAudioHardwareUnknownPropertyError;
    }
    switch (a->mSelector) {
    case kAudioObjectPropertyBaseClass:
    case kAudioObjectPropertyClass:
        *outDataSize = sizeof(AudioClassID);
        return kAudioHardwareNoError;
    case kAudioObjectPropertyOwner:
    case kAudioPlugInPropertyTranslateUIDToDevice:
    case kAudioPlugInPropertyTranslateUIDToBox:
    case kAudioPlugInPropertyTranslateUIDToClockDevice:
        *outDataSize = sizeof(AudioObjectID);
        return kAudioHardwareNoError;
    case kAudioPlugInPropertyBoxList:
    case kAudioPlugInPropertyClockDeviceList:
    case kAudioObjectPropertyCustomPropertyInfoList:
        *outDataSize = 0; // no boxes, no clock devices, no custom properties
        return kAudioHardwareNoError;
    case kAudioObjectPropertyName:
    case kAudioObjectPropertyManufacturer:
    case kAudioDevicePropertyDeviceUID:
    case kAudioDevicePropertyModelUID:
    case kAudioPlugInPropertyResourceBundle:
        *outDataSize = sizeof(CFStringRef);
        return kAudioHardwareNoError;
    case kAudioObjectPropertyOwnedObjects:
        if (obj == kObjectID_PlugIn || obj == kObjectID_Device) *outDataSize = sizeof(AudioObjectID);
        else *outDataSize = 0;
        return kAudioHardwareNoError;
    case kAudioPlugInPropertyDeviceList:
    case kAudioDevicePropertyRelatedDevices:
        *outDataSize = sizeof(AudioObjectID);
        return kAudioHardwareNoError;
    case kAudioDevicePropertyStreams:
        *outDataSize = (a->mScope == kAudioObjectPropertyScopeOutput) ? 0 : sizeof(AudioObjectID);
        return kAudioHardwareNoError;
    case kAudioObjectPropertyControlList:
        *outDataSize = 0;
        return kAudioHardwareNoError;
    case kAudioDevicePropertyNominalSampleRate:
        *outDataSize = sizeof(Float64);
        return kAudioHardwareNoError;
    case kAudioDevicePropertyAvailableNominalSampleRates:
        *outDataSize = sizeof(AudioValueRange);
        return kAudioHardwareNoError;
    case kAudioDevicePropertyPreferredChannelsForStereo:
        *outDataSize = 2 * sizeof(UInt32);
        return kAudioHardwareNoError;
    case kAudioDevicePropertyPreferredChannelLayout:
        *outDataSize = (UInt32)(offsetof(AudioChannelLayout, mChannelDescriptions) + kChannels * sizeof(AudioChannelDescription));
        return kAudioHardwareNoError;
    case kAudioStreamPropertyVirtualFormat:
    case kAudioStreamPropertyPhysicalFormat:
        *outDataSize = sizeof(AudioStreamBasicDescription);
        return kAudioHardwareNoError;
    case kAudioStreamPropertyAvailableVirtualFormats:
    case kAudioStreamPropertyAvailablePhysicalFormats:
        *outDataSize = sizeof(AudioStreamRangedDescription);
        return kAudioHardwareNoError;
    default:
        *outDataSize = sizeof(UInt32);
        return kAudioHardwareNoError;
    }
}

// ---- GetPropertyData ----

static OSStatus NM_GetPropertyData(AudioServerPlugInDriverRef d, AudioObjectID obj, pid_t pid,
                                   const AudioObjectPropertyAddress *a, UInt32 qsize, const void *q,
                                   UInt32 inDataSize, UInt32 *outDataSize, void *outData) {
    if (!NM_HasProperty(d, obj, pid, a)) {
        LogUnknown("GetPropertyData", obj, a);
        return kAudioHardwareUnknownPropertyError;
    }

    if (obj == kObjectID_PlugIn) {
        switch (a->mSelector) {
        case kAudioObjectPropertyBaseClass: RETURN_VALUE(AudioClassID, kAudioObjectClassID);
        case kAudioObjectPropertyClass: RETURN_VALUE(AudioClassID, kAudioPlugInClassID);
        case kAudioObjectPropertyOwner: RETURN_VALUE(AudioObjectID, kAudioObjectUnknown);
        case kAudioObjectPropertyManufacturer: RETURN_CFSTRING(kManufacturer);
        case kAudioObjectPropertyOwnedObjects:
        case kAudioPlugInPropertyDeviceList:
            if (inDataSize < sizeof(AudioObjectID)) { *outDataSize = 0; return kAudioHardwareNoError; }
            RETURN_VALUE(AudioObjectID, kObjectID_Device);
        case kAudioPlugInPropertyTranslateUIDToDevice: {
            AudioObjectID found = kAudioObjectUnknown;
            if (qsize == sizeof(CFStringRef) && q != NULL) {
                CFStringRef uid = *(const CFStringRef *)q;
                if (uid && CFStringCompare(uid, CFSTR(kDeviceUID), 0) == kCFCompareEqualTo) found = kObjectID_Device;
            }
            RETURN_VALUE(AudioObjectID, found);
        }
        case kAudioPlugInPropertyResourceBundle: RETURN_CFSTRING("");
        case kAudioPlugInPropertyBoxList:
        case kAudioPlugInPropertyClockDeviceList:
        case kAudioObjectPropertyCustomPropertyInfoList:
            *outDataSize = 0;
            return kAudioHardwareNoError;
        case kAudioPlugInPropertyTranslateUIDToBox:
        case kAudioPlugInPropertyTranslateUIDToClockDevice:
            RETURN_VALUE(AudioObjectID, kAudioObjectUnknown);
        }
    }
    if (a->mSelector == kAudioObjectPropertyCustomPropertyInfoList) {
        *outDataSize = 0;
        return kAudioHardwareNoError;
    }

    if (obj == kObjectID_Device) {
        switch (a->mSelector) {
        case kAudioObjectPropertyBaseClass: RETURN_VALUE(AudioClassID, kAudioObjectClassID);
        case kAudioObjectPropertyClass: RETURN_VALUE(AudioClassID, kAudioDeviceClassID);
        case kAudioObjectPropertyOwner: RETURN_VALUE(AudioObjectID, kObjectID_PlugIn);
        case kAudioObjectPropertyName: RETURN_CFSTRING(kDeviceName);
        case kAudioObjectPropertyManufacturer: RETURN_CFSTRING(kManufacturer);
        case kAudioDevicePropertyDeviceUID: RETURN_CFSTRING(kDeviceUID);
        case kAudioDevicePropertyModelUID: RETURN_CFSTRING(kModelUID);
        case kAudioDevicePropertyTransportType: RETURN_VALUE(UInt32, kAudioDeviceTransportTypeVirtual);
        case kAudioDevicePropertyClockDomain: RETURN_VALUE(UInt32, 0);
        case kAudioDevicePropertyDeviceIsAlive: RETURN_VALUE(UInt32, 1);
        case kAudioDevicePropertyDeviceIsRunning: {
            pthread_mutex_lock(&gStateMutex);
            UInt32 running = gIOCount > 0;
            pthread_mutex_unlock(&gStateMutex);
            RETURN_VALUE(UInt32, running);
        }
        case kAudioDevicePropertyDeviceCanBeDefaultDevice: RETURN_VALUE(UInt32, IsInput(a) ? 1 : 0);
        case kAudioDevicePropertyDeviceCanBeDefaultSystemDevice: RETURN_VALUE(UInt32, 0);
        case kAudioDevicePropertyLatency: RETURN_VALUE(UInt32, 0);
        case kAudioDevicePropertySafetyOffset: RETURN_VALUE(UInt32, 0);
        case kAudioDevicePropertyIsHidden: RETURN_VALUE(UInt32, 0);
        case kAudioDevicePropertyZeroTimeStampPeriod: RETURN_VALUE(UInt32, kZeroTimeStampPeriod);
        case kAudioDevicePropertyNominalSampleRate: RETURN_VALUE(Float64, kSampleRate);
        case kAudioDevicePropertyAvailableNominalSampleRates: {
            AudioValueRange r = {kSampleRate, kSampleRate};
            if (inDataSize < sizeof r) { *outDataSize = 0; return kAudioHardwareNoError; }
            RETURN_VALUE(AudioValueRange, r);
        }
        case kAudioObjectPropertyOwnedObjects:
        case kAudioDevicePropertyStreams:
            if (a->mScope == kAudioObjectPropertyScopeOutput || inDataSize < sizeof(AudioObjectID)) {
                *outDataSize = 0;
                return kAudioHardwareNoError;
            }
            RETURN_VALUE(AudioObjectID, kObjectID_Stream);
        case kAudioDevicePropertyRelatedDevices: RETURN_VALUE(AudioObjectID, kObjectID_Device);
        case kAudioObjectPropertyControlList:
            *outDataSize = 0;
            return kAudioHardwareNoError;
        case kAudioDevicePropertyPreferredChannelsForStereo: {
            if (inDataSize < 2 * sizeof(UInt32)) return kAudioHardwareBadPropertySizeError;
            ((UInt32 *)outData)[0] = 1;
            ((UInt32 *)outData)[1] = 2;
            *outDataSize = 2 * sizeof(UInt32);
            return kAudioHardwareNoError;
        }
        case kAudioDevicePropertyPreferredChannelLayout: {
            UInt32 size = (UInt32)(offsetof(AudioChannelLayout, mChannelDescriptions) + kChannels * sizeof(AudioChannelDescription));
            if (inDataSize < size) return kAudioHardwareBadPropertySizeError;
            AudioChannelLayout *l = (AudioChannelLayout *)outData;
            memset(l, 0, size);
            l->mChannelLayoutTag = kAudioChannelLayoutTag_UseChannelDescriptions;
            l->mNumberChannelDescriptions = kChannels;
            l->mChannelDescriptions[0].mChannelLabel = kAudioChannelLabel_Left;
            l->mChannelDescriptions[1].mChannelLabel = kAudioChannelLabel_Right;
            *outDataSize = size;
            return kAudioHardwareNoError;
        }
        }
    }

    if (obj == kObjectID_Stream) {
        switch (a->mSelector) {
        case kAudioObjectPropertyBaseClass: RETURN_VALUE(AudioClassID, kAudioObjectClassID);
        case kAudioObjectPropertyClass: RETURN_VALUE(AudioClassID, kAudioStreamClassID);
        case kAudioObjectPropertyOwner: RETURN_VALUE(AudioObjectID, kObjectID_Device);
        case kAudioObjectPropertyOwnedObjects:
            *outDataSize = 0;
            return kAudioHardwareNoError;
        case kAudioStreamPropertyIsActive: RETURN_VALUE(UInt32, 1);
        case kAudioStreamPropertyDirection: RETURN_VALUE(UInt32, 1); // 1 = input
        case kAudioStreamPropertyTerminalType: RETURN_VALUE(UInt32, kAudioStreamTerminalTypeMicrophone);
        case kAudioStreamPropertyStartingChannel: RETURN_VALUE(UInt32, 1);
        case kAudioStreamPropertyLatency: RETURN_VALUE(UInt32, 0);
        case kAudioStreamPropertyVirtualFormat:
        case kAudioStreamPropertyPhysicalFormat: RETURN_VALUE(AudioStreamBasicDescription, StreamFormat());
        case kAudioStreamPropertyAvailableVirtualFormats:
        case kAudioStreamPropertyAvailablePhysicalFormats: {
            AudioStreamRangedDescription r;
            r.mFormat = StreamFormat();
            r.mSampleRateRange.mMinimum = kSampleRate;
            r.mSampleRateRange.mMaximum = kSampleRate;
            if (inDataSize < sizeof r) { *outDataSize = 0; return kAudioHardwareNoError; }
            RETURN_VALUE(AudioStreamRangedDescription, r);
        }
        }
    }
    LogUnknown("GetPropertyData (no value)", obj, a);
    return kAudioHardwareUnknownPropertyError;
}

static OSStatus NM_SetPropertyData(AudioServerPlugInDriverRef d, AudioObjectID obj, pid_t pid,
                                   const AudioObjectPropertyAddress *a, UInt32 qsize, const void *q,
                                   UInt32 inDataSize, const void *inData) {
    (void)qsize; (void)q;
    if (!NM_HasProperty(d, obj, pid, a)) return kAudioHardwareUnknownPropertyError;
    // One fixed format and rate: accept a "set" to the same value only.
    if (obj == kObjectID_Device && a->mSelector == kAudioDevicePropertyNominalSampleRate) {
        if (inDataSize < sizeof(Float64)) return kAudioHardwareBadPropertySizeError;
        return *(const Float64 *)inData == kSampleRate ? kAudioHardwareNoError : kAudioDeviceUnsupportedFormatError;
    }
    if (obj == kObjectID_Stream && (a->mSelector == kAudioStreamPropertyVirtualFormat ||
                                    a->mSelector == kAudioStreamPropertyPhysicalFormat)) {
        if (inDataSize < sizeof(AudioStreamBasicDescription)) return kAudioHardwareBadPropertySizeError;
        const AudioStreamBasicDescription *f = inData;
        AudioStreamBasicDescription ours = StreamFormat();
        return (f->mSampleRate == ours.mSampleRate && f->mChannelsPerFrame == ours.mChannelsPerFrame &&
                f->mFormatID == ours.mFormatID && f->mFormatFlags == ours.mFormatFlags)
                   ? kAudioHardwareNoError
                   : kAudioDeviceUnsupportedFormatError;
    }
    return kAudioHardwareUnsupportedOperationError;
}

// ---- IO ----

static OSStatus NM_StartIO(AudioServerPlugInDriverRef d, AudioObjectID dev, UInt32 client) {
    (void)d; (void)client;
    if (dev != kObjectID_Device) return kAudioHardwareBadObjectError;
    pthread_mutex_lock(&gStateMutex);
    if (gIOCount++ == 0) {
        gNumberTimeStamps = 0;
        gAnchorHostTime = mach_absolute_time();
        if (gAudio) netcam_audio_set_active(gAudio, 1);
        os_log(sLog, "netcam mic: recording started, subscribing to the sender");
    }
    pthread_mutex_unlock(&gStateMutex);
    return kAudioHardwareNoError;
}

static OSStatus NM_StopIO(AudioServerPlugInDriverRef d, AudioObjectID dev, UInt32 client) {
    (void)d; (void)client;
    if (dev != kObjectID_Device) return kAudioHardwareBadObjectError;
    pthread_mutex_lock(&gStateMutex);
    if (gIOCount > 0 && --gIOCount == 0) {
        if (gAudio) {
            netcam_audio_set_active(gAudio, 0);
            uint64_t packets = 0, lost = 0, underruns = 0;
            netcam_audio_stats(gAudio, &packets, &lost, &underruns);
            os_log(sLog, "netcam mic: recording stopped (packets %llu, lost %llu, underruns %llu)",
                   (unsigned long long)packets, (unsigned long long)lost, (unsigned long long)underruns);
        }
    }
    pthread_mutex_unlock(&gStateMutex);
    return kAudioHardwareNoError;
}

static OSStatus NM_GetZeroTimeStamp(AudioServerPlugInDriverRef d, AudioObjectID dev, UInt32 client,
                                    Float64 *outSampleTime, UInt64 *outHostTime, UInt64 *outSeed) {
    (void)d; (void)client;
    if (dev != kObjectID_Device) return kAudioHardwareBadObjectError;
    // A virtual clock at exactly the nominal rate, from the host clock: one
    // timestamp per kZeroTimeStampPeriod frames (as in Apple's NullAudio).
    pthread_mutex_lock(&gStateMutex);
    UInt64 now = mach_absolute_time();
    Float64 ticksPerPeriod = gHostTicksPerFrame * (Float64)kZeroTimeStampPeriod;
    UInt64 next = gAnchorHostTime + (UInt64)((Float64)(gNumberTimeStamps + 1) * ticksPerPeriod);
    if (next <= now) gNumberTimeStamps++;
    *outSampleTime = (Float64)(gNumberTimeStamps * kZeroTimeStampPeriod);
    *outHostTime = gAnchorHostTime + (UInt64)((Float64)gNumberTimeStamps * ticksPerPeriod);
    *outSeed = 1;
    pthread_mutex_unlock(&gStateMutex);
    return kAudioHardwareNoError;
}

static OSStatus NM_WillDoIOOperation(AudioServerPlugInDriverRef d, AudioObjectID dev, UInt32 client, UInt32 op,
                                     Boolean *outWillDo, Boolean *outWillDoInPlace) {
    (void)d; (void)client;
    if (dev != kObjectID_Device) return kAudioHardwareBadObjectError;
    *outWillDo = (op == kAudioServerPlugInIOOperationReadInput);
    *outWillDoInPlace = true;
    return kAudioHardwareNoError;
}

static OSStatus NM_BeginIOOperation(AudioServerPlugInDriverRef d, AudioObjectID dev, UInt32 client, UInt32 op,
                                    UInt32 frames, const AudioServerPlugInIOCycleInfo *info) {
    (void)d; (void)client; (void)op; (void)frames; (void)info;
    return dev == kObjectID_Device ? kAudioHardwareNoError : kAudioHardwareBadObjectError;
}

static OSStatus NM_DoIOOperation(AudioServerPlugInDriverRef d, AudioObjectID dev, AudioObjectID stream, UInt32 client,
                                 UInt32 op, UInt32 frames, const AudioServerPlugInIOCycleInfo *info, void *ioMainBuffer,
                                 void *ioSecondaryBuffer) {
    (void)d; (void)client; (void)info; (void)ioSecondaryBuffer;
    if (dev != kObjectID_Device || stream != kObjectID_Stream) return kAudioHardwareBadObjectError;
    if (op == kAudioServerPlugInIOOperationReadInput && ioMainBuffer != NULL) {
        if (gAudio) {
            // Real-time safe: lock-free ring + resampler, no allocation.
            netcam_audio_read(gAudio, (float *)ioMainBuffer, frames);
        } else {
            memset(ioMainBuffer, 0, (size_t)frames * kBytesPerFrame);
        }
    }
    return kAudioHardwareNoError;
}

static OSStatus NM_EndIOOperation(AudioServerPlugInDriverRef d, AudioObjectID dev, UInt32 client, UInt32 op,
                                  UInt32 frames, const AudioServerPlugInIOCycleInfo *info) {
    (void)d; (void)client; (void)op; (void)frames; (void)info;
    return dev == kObjectID_Device ? kAudioHardwareNoError : kAudioHardwareBadObjectError;
}
