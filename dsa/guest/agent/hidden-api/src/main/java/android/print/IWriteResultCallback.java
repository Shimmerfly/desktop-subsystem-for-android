package android.print;

import android.os.Binder;
import android.os.IBinder;
import android.os.ICancellationSignal;
import android.os.IInterface;
import android.os.RemoteException;

/** The answer to an adapter's write call (a oneway AIDL interface); declarations only. */
public interface IWriteResultCallback extends IInterface {
    void onWriteStarted(ICancellationSignal cancellation, int sequence) throws RemoteException;

    void onWriteFinished(PageRange[] pages, int sequence) throws RemoteException;

    void onWriteFailed(CharSequence error, int sequence) throws RemoteException;

    void onWriteCanceled(int sequence) throws RemoteException;

    abstract class Stub extends Binder implements IWriteResultCallback {
        public Stub() {
            throw new RuntimeException("Stub!");
        }

        @Override
        public IBinder asBinder() {
            throw new RuntimeException("Stub!");
        }
    }
}
