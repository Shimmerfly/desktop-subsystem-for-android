package android.print;

import android.os.Binder;
import android.os.IBinder;
import android.os.ICancellationSignal;
import android.os.IInterface;
import android.os.RemoteException;

/** The answer to an adapter's layout call (a oneway AIDL interface); declarations only. */
public interface ILayoutResultCallback extends IInterface {
    void onLayoutStarted(ICancellationSignal cancellation, int sequence) throws RemoteException;

    void onLayoutFinished(PrintDocumentInfo info, boolean changed, int sequence) throws RemoteException;

    void onLayoutFailed(CharSequence error, int sequence) throws RemoteException;

    void onLayoutCanceled(int sequence) throws RemoteException;

    abstract class Stub extends Binder implements ILayoutResultCallback {
        public Stub() {
            throw new RuntimeException("Stub!");
        }

        @Override
        public IBinder asBinder() {
            throw new RuntimeException("Stub!");
        }
    }
}
