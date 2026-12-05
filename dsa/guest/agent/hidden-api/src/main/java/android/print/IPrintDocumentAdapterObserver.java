package android.print;

import android.os.Binder;
import android.os.IBinder;
import android.os.IInterface;
import android.os.RemoteException;

/** Told when the printing app's activity is destroyed (a oneway AIDL interface); declarations only. */
public interface IPrintDocumentAdapterObserver extends IInterface {
    void onDestroy() throws RemoteException;

    abstract class Stub extends Binder implements IPrintDocumentAdapterObserver {
        public Stub() {
            throw new RuntimeException("Stub!");
        }

        @Override
        public IBinder asBinder() {
            throw new RuntimeException("Stub!");
        }
    }
}
