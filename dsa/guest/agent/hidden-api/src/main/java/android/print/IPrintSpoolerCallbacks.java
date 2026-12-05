package android.print;

import android.graphics.drawable.Icon;
import android.os.Binder;
import android.os.IBinder;
import android.os.IInterface;
import android.os.RemoteException;
import java.util.List;

/** The print spooler's answers (a oneway AIDL interface; the same in Android 16 and 17); declarations only. */
public interface IPrintSpoolerCallbacks extends IInterface {
    void onGetPrintJobInfosResult(List<PrintJobInfo> printJob, int sequence) throws RemoteException;

    void onCancelPrintJobResult(boolean canceled, int sequence) throws RemoteException;

    void onSetPrintJobStateResult(boolean success, int sequence) throws RemoteException;

    void onSetPrintJobTagResult(boolean success, int sequence) throws RemoteException;

    void onGetPrintJobInfoResult(PrintJobInfo printJob, int sequence) throws RemoteException;

    void onGetCustomPrinterIconResult(Icon icon, int sequence) throws RemoteException;

    void onCustomPrinterIconCached(int sequence) throws RemoteException;

    void customPrinterIconCacheCleared(int sequence) throws RemoteException;

    abstract class Stub extends Binder implements IPrintSpoolerCallbacks {
        public Stub() {
            throw new RuntimeException("Stub!");
        }

        @Override
        public IBinder asBinder() {
            throw new RuntimeException("Stub!");
        }
    }
}
