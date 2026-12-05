package android.print;

import android.os.IBinder;
import android.os.IInterface;
import android.os.RemoteException;

/**
 * The print spooler's binder (a oneway AIDL interface; the same in Android 16 and 17), of which
 * the agent uses only the calls that record a job; declarations only.
 */
public interface IPrintSpooler extends IInterface {
    void createPrintJob(PrintJobInfo printJob) throws RemoteException;

    void setPrintJobState(PrintJobId printJobId, int status, String stateReason,
            IPrintSpoolerCallbacks callback, int sequence) throws RemoteException;

    abstract class Stub extends android.os.Binder implements IPrintSpooler {
        public static IPrintSpooler asInterface(IBinder obj) {
            throw new RuntimeException("Stub!");
        }
    }
}
